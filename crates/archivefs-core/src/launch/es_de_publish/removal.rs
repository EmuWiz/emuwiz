//! Undo for a game-list publication: take out only the entries EmuWiz added.
//!
//! A publication only ever inserts `<game>` entries holding a path and a
//! name. Undo removes such an entry only while it is still exactly that. An
//! entry changed since (ES-DE or the person added play counts, artwork, a
//! description...) is reported and left alone, and so is everything else in
//! the file: nothing is reserialised, only the unchanged entries' own bytes
//! are cut out. The caller decides what a changed entry means for the links.
use super::*;
use quick_xml::events::Event;

/// One entry a publication added, as decoded text (not XML-escaped).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EsDePublishedEntry {
    pub path: String,
    pub name: String,
}

/// What one linked-library export published into one game list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EsDePublishedList {
    pub gamelist_path: PathBuf,
    pub added: Vec<EsDePublishedEntry>,
}

/// Every game list one export published into; kept beside its journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EsDePublicationRecord {
    pub version: u32,
    pub lists: Vec<EsDePublishedList>,
}

const RECORD_VERSION: u32 = 1;
const RECORD_MAX_BYTES: u64 = 16 * 1024 * 1024;

impl EsDeGamelistPublication {
    /// The entries this publication adds, for [`record_es_de_publication`].
    pub fn published_entries(&self) -> Vec<EsDePublishedEntry> {
        self.added
            .iter()
            .filter_map(|entry| {
                Some(EsDePublishedEntry {
                    path: entry.destination_path.to_str()?.to_string(),
                    name: entry.dat_entry_name.clone(),
                })
            })
            .collect()
    }
}

/// Where the record for export `transaction_id` lives in `journal_dir`.
pub fn es_de_publication_record_path(journal_dir: &Path, transaction_id: &str) -> Option<PathBuf> {
    crate::dat::rename_apply::journal_path(journal_dir, transaction_id)
        .map(|journal| journal.with_extension("es-de-gamelist"))
}

/// The record for an export, or `None` when it never published a game list.
pub fn read_es_de_publication_record(
    journal_dir: &Path,
    transaction_id: &str,
) -> Result<Option<EsDePublicationRecord>, String> {
    let path = es_de_publication_record_path(journal_dir, transaction_id)
        .ok_or("invalid transaction identifier")?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("game-list record is unavailable: {e}")),
    };
    if !metadata.is_file() || metadata.len() > RECORD_MAX_BYTES {
        return Err("game-list record is not a readable regular file".into());
    }
    let text =
        fs::read_to_string(&path).map_err(|e| format!("game-list record is unreadable: {e}"))?;
    let record: EsDePublicationRecord =
        serde_json::from_str(&text).map_err(|e| format!("game-list record is damaged: {e}"))?;
    if record.version != RECORD_VERSION {
        return Err("game-list record is from a newer EmuWiz".into());
    }
    Ok(Some(record))
}

/// Remembers what an applied `publication` added, for the export
/// `transaction_id`. Publishing again for the same export adds to the record.
pub fn record_es_de_publication(
    journal_dir: &Path,
    transaction_id: &str,
    publication: &EsDeGamelistPublication,
) -> Result<(), String> {
    let added = publication.published_entries();
    if added.is_empty() {
        return Ok(());
    }
    let path = es_de_publication_record_path(journal_dir, transaction_id)
        .ok_or("invalid transaction identifier")?;
    let mut record = read_es_de_publication_record(journal_dir, transaction_id)?.unwrap_or(
        EsDePublicationRecord {
            version: RECORD_VERSION,
            lists: Vec::new(),
        },
    );
    match record
        .lists
        .iter_mut()
        .find(|list| list.gamelist_path == publication.gamelist_path)
    {
        Some(list) => {
            for entry in added {
                if !list.added.contains(&entry) {
                    list.added.push(entry);
                }
            }
        }
        None => record.lists.push(EsDePublishedList {
            gamelist_path: publication.gamelist_path.clone(),
            added,
        }),
    }
    let text = serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?;
    crate::atomic_write_text(&path, &text).map_err(|e| e.to_string())
}

/// A reviewed removal for one game list. Nothing is written while planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsDeGamelistRemoval {
    pub gamelist_path: PathBuf,
    /// Entries that are still exactly what EmuWiz wrote; these are removed.
    pub removed: Vec<String>,
    /// Entries changed since publication (or ambiguous); left alone.
    pub changed_since: Vec<String>,
    /// Entries no longer in the list; nothing to do.
    pub already_gone: Vec<String>,
    previous_content: Option<String>,
    /// `None` when there is nothing to write.
    new_content: Option<String>,
    evidence: DestinationEvidence,
}

struct GameElement {
    start: usize,
    end: usize,
    path: String,
    name: String,
    /// Exactly one `<path>` and one `<name>`, no attributes, nothing else.
    plain: bool,
}

/// Byte spans and decoded path/name of every direct `<game>` child. The text
/// has already passed [`xml::inspect`], so structure errors cannot occur here;
/// anything unexpected only makes an element "not plain".
fn game_elements(text: &str, path: &Path) -> Result<Vec<GameElement>, EsDePublicationError> {
    let fail = |detail: String| EsDePublicationError::MalformedGamelist {
        path: path.into(),
        detail,
    };
    let bom = if text.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let mut reader = quick_xml::Reader::from_str(&text[bom..]);
    let mut depth = 0usize;
    let mut elements = Vec::new();
    let mut current: Option<GameElement> = None;
    // Inside the current game: which child is open, and how many of each.
    let mut child: Option<&'static str> = None;
    let (mut paths, mut names) = (0, 0);
    loop {
        let before = bom + reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|e| fail(e.to_string()))?;
        let after = bom + reader.buffer_position() as usize;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let empty = matches!(event, Event::Empty(_));
                let has_attributes = e.attributes().next().is_some();
                if depth == 1 && e.name().as_ref() == b"game" {
                    current = Some(GameElement {
                        start: before,
                        end: after,
                        path: String::new(),
                        name: String::new(),
                        plain: !has_attributes && !empty,
                    });
                    (paths, names) = (0, 0);
                    if empty {
                        elements.extend(current.take());
                    }
                } else if let Some(game) = current.as_mut() {
                    let field = match e.name().as_ref() {
                        b"path" if depth == 2 => Some("path"),
                        b"name" if depth == 2 => Some("name"),
                        _ => None,
                    };
                    match field {
                        Some("path") => paths += 1,
                        Some(_) => names += 1,
                        None => game.plain = false,
                    }
                    if has_attributes {
                        game.plain = false;
                    }
                    if !empty {
                        child = field;
                    }
                }
                if !empty {
                    depth += 1;
                }
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 2 {
                    child = None;
                }
                if depth == 1
                    && let Some(mut game) = current.take()
                {
                    game.end = after;
                    game.plain &= paths == 1 && names == 1;
                    elements.push(game);
                }
            }
            Event::Text(e) => {
                let decoded = e.decode().map_err(|e| fail(e.to_string()))?;
                push_text(&mut current, child, depth, &decoded);
            }
            Event::CData(e) => {
                let decoded = e.decode().map_err(|e| fail(e.to_string()))?;
                push_text(&mut current, child, depth, &decoded);
            }
            Event::GeneralRef(e) => {
                let value =
                    if let Some(c) = e.resolve_char_ref().map_err(|e| fail(e.to_string()))? {
                        c.to_string()
                    } else {
                        quick_xml::escape::resolve_predefined_entity(
                            &e.decode().map_err(|e| fail(e.to_string()))?,
                        )
                        .ok_or_else(|| fail("unsupported entity reference".into()))?
                        .to_string()
                    };
                push_text(&mut current, child, depth, &value);
            }
            Event::Comment(_) | Event::PI(_) => {
                if let Some(game) = current.as_mut() {
                    game.plain = false;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(elements)
}

/// Text inside the open game: into its path or name, or (when it is anything
/// but layout whitespace elsewhere) a sign the entry is not plain.
fn push_text(
    current: &mut Option<GameElement>,
    child: Option<&'static str>,
    depth: usize,
    text: &str,
) {
    let Some(game) = current.as_mut() else {
        return;
    };
    match child {
        Some("path") if depth == 3 => game.path.push_str(text),
        Some(_) if depth == 3 => game.name.push_str(text),
        _ if text.trim().is_empty() => {}
        _ => game.plain = false,
    }
}

/// Plans the removal of `added` from the game list at `gamelist_path`.
pub fn plan_es_de_gamelist_removal(
    gamelist_path: &Path,
    added: &[EsDePublishedEntry],
) -> Result<EsDeGamelistRemoval, EsDePublicationError> {
    if has_unresolved_es_de_gamelist_recovery(gamelist_path) {
        return Err(EsDePublicationError::UnresolvedRecovery {
            recovery_path: es_de_gamelist_recovery_path(gamelist_path),
        });
    }
    let evidence = DestinationEvidence::capture(gamelist_path)?;
    let previous_content = read_current(gamelist_path)?;
    let mut removal = EsDeGamelistRemoval {
        gamelist_path: gamelist_path.to_path_buf(),
        removed: Vec::new(),
        changed_since: Vec::new(),
        already_gone: Vec::new(),
        previous_content,
        new_content: None,
        evidence,
    };
    let Some(text) = removal.previous_content.clone() else {
        removal.already_gone = added.iter().map(|entry| entry.path.clone()).collect();
        return Ok(removal);
    };
    let before = xml::inspect(&text, gamelist_path)?;
    let elements = game_elements(&text, gamelist_path)?;
    let mut spans = Vec::new();
    for entry in added {
        let matching: Vec<&GameElement> = elements
            .iter()
            .filter(|element| element.path == entry.path)
            .collect();
        match matching.as_slice() {
            [] => removal.already_gone.push(entry.path.clone()),
            [one] if one.plain && one.name == entry.name => {
                spans.push(whole_lines(&text, one.start, one.end));
                removal.removed.push(entry.path.clone());
            }
            _ => removal.changed_since.push(entry.path.clone()),
        }
    }
    if spans.is_empty() {
        return Ok(removal);
    }
    spans.sort_unstable();
    spans.dedup();
    let mut new = text.clone();
    for (start, end) in spans.iter().rev() {
        new.replace_range(*start..*end, "");
    }
    // Independent check of the result: exactly the removed entries are gone,
    // every other entry, folder and element is still there.
    let after = xml::inspect(&new, gamelist_path)?;
    let gone: std::collections::BTreeSet<&String> = removal.removed.iter().collect();
    let expected_paths: std::collections::BTreeSet<&String> = before
        .paths
        .iter()
        .filter(|path| !gone.contains(path))
        .collect();
    if after.games + spans.len() != before.games
        || after.folders != before.folders
        || after.other_elements != before.other_elements
        || after
            .paths
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            != expected_paths
    {
        return Err(conflict(
            gamelist_path,
            "removal would change entries EmuWiz did not add; nothing was changed",
        ));
    }
    removal.new_content = Some(new);
    Ok(removal)
}

/// Widens an element's span to its whole line(s) when it has them to itself,
/// so removing an untouched entry restores the bytes from before publication.
fn whole_lines(text: &str, start: usize, end: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut line_start = start;
    while line_start > 0 && matches!(bytes[line_start - 1], b' ' | b'\t') {
        line_start -= 1;
    }
    if line_start > 0 && bytes[line_start - 1] != b'\n' {
        return (start, end);
    }
    if text[end..].starts_with("\r\n") {
        (line_start, end + 2)
    } else if text[end..].starts_with('\n') {
        (line_start, end + 1)
    } else {
        (start, end)
    }
}

impl EsDeGamelistRemoval {
    /// Whether applying this would write anything.
    pub fn changes_the_list(&self) -> bool {
        self.new_content.is_some()
    }

    /// What the list still points at once this removal is applied.
    pub fn references_after(
        &self,
        rom_root: Option<&Path>,
    ) -> Result<EsDeGamelistReferences, EsDePublicationError> {
        match self.new_content.as_ref().or(self.previous_content.as_ref()) {
            Some(text) => references_in(text, &self.gamelist_path, rom_root),
            None => Ok(EsDeGamelistReferences::default()),
        }
    }
}

/// Everything one or more game lists point at, so a link one of them still
/// lists is never removed.
#[derive(Debug, Clone, Default)]
pub struct EsDeGamelistReferences {
    /// The referenced paths, made absolute (`./` against the ROM folder).
    paths: std::collections::BTreeSet<PathBuf>,
    /// Device and inode of each referenced object that exists, not following
    /// a final symlink: the same link is recognised however it is spelled.
    identities: std::collections::BTreeSet<(u64, u64)>,
    /// File names of entries whose folder could not be worked out; any link
    /// with such a name is treated as referenced.
    unresolved_names: std::collections::BTreeSet<std::ffi::OsString>,
    /// Lists that could not be checked (unreadable, or not understood as a
    /// game list). Such a list is never trusted to point at nothing: every
    /// link it could reference is treated as referenced (see
    /// [`UncheckedList::could_reference`]).
    unchecked: Vec<UncheckedList>,
}

/// A game list EmuWiz could not check, and what is known about where its
/// entries can point.
#[derive(Debug, Clone)]
struct UncheckedList {
    path: PathBuf,
}

impl UncheckedList {
    /// Whether this list could reference `link`: always. Owner (2026-12-04,
    /// 05): a list whose content cannot be read, or whose game paths cannot
    /// all be accounted for, may hold absolute or relative paths leading
    /// anywhere; a different folder, or a name not found in it, is no proof
    /// of independence. Every link is kept until it can be checked again.
    fn could_reference(&self, _link: &Path) -> bool {
        true
    }
}

impl EsDeGamelistReferences {
    /// A list that cannot be checked at all (for example one inside a system
    /// folder that is a link): every link it could reference is kept.
    pub fn unchecked(path: PathBuf) -> Self {
        Self {
            unchecked: vec![UncheckedList { path }],
            ..Default::default()
        }
    }

    pub fn extend(&mut self, other: EsDeGamelistReferences) {
        self.paths.extend(other.paths);
        self.identities.extend(other.identities);
        self.unresolved_names.extend(other.unresolved_names);
        self.unchecked.extend(other.unchecked);
    }

    /// Lists that could not be checked, whose possible links are kept.
    pub fn unchecked_lists(&self) -> Vec<PathBuf> {
        self.unchecked
            .iter()
            .map(|list| list.path.clone())
            .collect()
    }

    /// The unchecked list that could reference `link`, if any: why it is
    /// kept when no checked list points at it.
    pub fn unchecked_reason(&self, link: &Path) -> Option<&Path> {
        self.unchecked
            .iter()
            .find(|list| list.could_reference(link))
            .map(|list| list.path.as_path())
    }

    /// Whether a list that was checked points at `link`.
    pub fn checked_references(&self, link: &Path) -> bool {
        self.paths.contains(link)
            || link
                .file_name()
                .is_some_and(|name| self.unresolved_names.contains(name))
            || object_identity(link).is_some_and(|identity| self.identities.contains(&identity))
    }

    /// Whether any of the lists points at `link`, or could (an unchecked
    /// list): such a link is kept.
    pub fn references(&self, link: &Path) -> bool {
        self.checked_references(link) || self.unchecked_reason(link).is_some()
    }
}

#[cfg(unix)]
fn object_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path)
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn object_identity(_path: &Path) -> Option<(u64, u64)> {
    None
}

fn references_in(
    text: &str,
    gamelist_path: &Path,
    rom_root: Option<&Path>,
) -> Result<EsDeGamelistReferences, EsDePublicationError> {
    let xml = xml::inspect(text, gamelist_path)?;
    Ok(references_from(
        xml.paths.iter().map(String::as_str),
        rom_root,
    ))
}

/// What a game list's text points at. Only a complete document counts as
/// an inventory: one `gameList` root, closed, with nothing malformed (the
/// same check as before a list is written). Owner (2026-12-05): a list cut
/// off, part-written or malformed is never one, however whole the paths
/// still in it look: it is unchecked, and every link is kept.
pub(super) fn references_of_text(
    text: &str,
    gamelist_path: &Path,
    rom_root: Option<&Path>,
) -> EsDeGamelistReferences {
    references_in(text, gamelist_path, rom_root).unwrap_or_else(|_| EsDeGamelistReferences {
        unchecked: vec![UncheckedList {
            path: gamelist_path.to_path_buf(),
        }],
        ..Default::default()
    })
}

/// What tells one state of a file from another: where it is, how long, and
/// when it and its record last changed.
#[cfg(unix)]
fn file_state(path: &Path) -> Option<(u64, u64, u64, i64, i64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(path).ok()?;
    Some((
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    ))
}

#[cfg(not(unix))]
fn file_state(path: &Path) -> Option<(u64, u64, u64, i64, i64, i64, i64)> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some((
        0,
        0,
        metadata.len(),
        modified.as_secs() as i64,
        i64::from(modified.subsec_nanos()),
        0,
        0,
    ))
}

/// What the written game paths of one list point at, resolved the same way
/// from the paths a complete list was parsed into.
fn references_from<'a>(
    written_paths: impl Iterator<Item = &'a str>,
    rom_root: Option<&Path>,
) -> EsDeGamelistReferences {
    let mut references = EsDeGamelistReferences::default();
    for written in written_paths {
        let trimmed = written.trim();
        let absolute = if let Some(path) = matching::lexical_absolute(trimmed) {
            Some(path)
        } else if let Some(rest) = trimmed.strip_prefix("./") {
            rom_root
                .map(|root| root.join(rest))
                .and_then(|path| matching::lexical_absolute(path.to_str()?))
        } else {
            None
        };
        match absolute {
            Some(path) => {
                if let Some(identity) = object_identity(&path) {
                    references.identities.insert(identity);
                }
                references.paths.insert(path);
            }
            None => {
                if let Some(name) = Path::new(trimmed).file_name() {
                    references.unresolved_names.insert(name.to_os_string());
                }
            }
        }
    }
    references
}

/// What a bounded read of one file gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedRead {
    /// The whole file, no larger than the limit asked for.
    Bytes(Vec<u8>),
    /// It could not be read in time or at all (storage stalled or offline,
    /// unreadable, larger than the limit). What it would show stays unknown,
    /// so whatever it could concern is kept. The text says why, for the
    /// person.
    NotChecked(String),
    /// Like `NotChecked`, but because too many earlier reads are still stuck
    /// on storage that does not answer: worth a Recheck once they finish.
    Busy(String),
}

/// How Undo reads game lists and sheets. The GUI passes the shared bounded
/// reader (a stalled archive mount can never hold it up); tests and local
/// callers read directly.
pub trait GameFileReader: Sync {
    fn read_bounded(&self, path: &Path, max_bytes: u64) -> BoundedRead;
}

/// Reads directly, for files known to be local and for tests.
pub struct DirectReader;

impl GameFileReader for DirectReader {
    fn read_bounded(&self, path: &Path, max_bytes: u64) -> BoundedRead {
        use std::io::Read;
        let mut bytes = Vec::new();
        match fs::File::open(path).and_then(|file| {
            file.take(max_bytes.saturating_add(1))
                .read_to_end(&mut bytes)
        }) {
            Ok(_) if bytes.len() as u64 > max_bytes => {
                BoundedRead::NotChecked("too large to check".into())
            }
            Ok(_) => BoundedRead::Bytes(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                BoundedRead::NotChecked("not found".into())
            }
            Err(error) => BoundedRead::NotChecked(format!("could not be read: {error}")),
        }
    }
}

fn from_shared_reader(
    read: Result<Vec<u8>, crate::source_availability::ReadRefusal>,
) -> BoundedRead {
    use crate::source_availability::{Availability, ReadRefusal};
    match read {
        Ok(bytes) => BoundedRead::Bytes(bytes),
        Err(ReadRefusal::TooLarge { .. }) => BoundedRead::NotChecked("too large to check".into()),
        Err(ReadRefusal::Storage(result)) if result.availability == Availability::NotChecked => {
            BoundedRead::Busy(result.detail)
        }
        Err(ReadRefusal::Storage(result)) => BoundedRead::NotChecked(result.detail),
    }
}

/// The shared bounded reader (#760): a file on storage that stalls is given
/// up at a deadline, and its stuck reader counts against the one budget the
/// whole app shares, so repeated previews never pile readers up.
impl GameFileReader for crate::source_availability::SourceProber {
    fn read_bounded(&self, path: &Path, max_bytes: u64) -> BoundedRead {
        let max = usize::try_from(max_bytes).unwrap_or(usize::MAX);
        from_shared_reader(crate::source_availability::SourceProber::read_bounded(
            self, path, max,
        ))
    }
}

/// The shared bounded reader with every file taken as kept on the given
/// storage, whatever the mount table says: for tests against controlled
/// stalled storage (a pipe in a local folder).
pub struct ReadAsStorage<'a>(
    pub &'a crate::source_availability::SourceProber,
    pub crate::save_library::storage::Storage,
);

impl GameFileReader for ReadAsStorage<'_> {
    fn read_bounded(&self, path: &Path, max_bytes: u64) -> BoundedRead {
        let max = usize::try_from(max_bytes).unwrap_or(usize::MAX);
        from_shared_reader(self.0.read_as(path, max, self.1))
    }
}

/// The largest game list Undo reads (as when publishing).
pub const GAMELIST_READ_MAX: u64 = 16 * 1024 * 1024;

/// Sheets that name the other files of a game (tracks, discs).
const SHEET_EXTENSIONS: [&str; 5] = ["cue", "gdi", "m3u", "ccd", "toc"];
const SHEET_MAX_BYTES: u64 = 1024 * 1024;

/// `keep` plus every link a kept game needs: any candidate in the same
/// folder whose file name a kept cue/gdi/m3u/ccd/toc sheet mentions,
/// followed through sheets that name sheets (m3u -> cue -> bin). A kept
/// game is never left with its tracks or discs removed. Sheets are read
/// (never written) through their links, at most 1 MiB each.
///
/// A kept sheet that cannot be read in full (its storage is offline, it is
/// unreadable, or it is larger than the limit) keeps every candidate in its
/// folder, since what it names cannot be known; such sheets are returned
/// beside the set so the result can say why.
pub fn with_companions(
    keep: std::collections::BTreeSet<PathBuf>,
    candidates: &[&Path],
    reader: &dyn GameFileReader,
) -> (std::collections::BTreeSet<PathBuf>, Vec<(PathBuf, String)>) {
    let mut keep = keep;
    let mut unreadable = Vec::new();
    let mut pending: Vec<PathBuf> = keep.iter().cloned().collect();
    let target = |link: &Path| fs::read_link(link).ok();
    while let Some(sheet) = pending.pop() {
        // Another link to the same file is the same game: keep it too.
        if let Some(shared) = target(&sheet) {
            for candidate in candidates {
                if !keep.contains(*candidate) && target(candidate).as_ref() == Some(&shared) {
                    keep.insert(candidate.to_path_buf());
                    pending.push(candidate.to_path_buf());
                }
            }
        }
        let is_sheet = sheet
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                SHEET_EXTENSIONS
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
            });
        if !is_sheet {
            continue;
        }
        let bytes = match reader.read_bounded(&sheet, SHEET_MAX_BYTES) {
            BoundedRead::Bytes(bytes) => Some(bytes),
            BoundedRead::NotChecked(why) | BoundedRead::Busy(why) => {
                unreadable.push((sheet.clone(), why));
                None
            }
        };
        let Some(bytes) = bytes else {
            for candidate in candidates {
                if !keep.contains(*candidate) && candidate.parent() == sheet.parent() {
                    keep.insert(candidate.to_path_buf());
                    pending.push(candidate.to_path_buf());
                }
            }
            continue;
        };
        let text = String::from_utf8_lossy(&bytes).to_lowercase();
        for candidate in candidates {
            if keep.contains(*candidate) || candidate.parent() != sheet.parent() {
                continue;
            }
            let Some(name) = candidate.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if text.contains(&name.to_lowercase()) {
                keep.insert(candidate.to_path_buf());
                pending.push(candidate.to_path_buf());
            }
        }
    }
    (keep, unreadable)
}

/// The entries a publication added: plain `<game>` entries in `after`
/// whose path was not in `previous`.
pub(super) fn entries_added(
    previous: Option<&str>,
    after: &str,
    gamelist_path: &Path,
) -> Result<Vec<EsDePublishedEntry>, EsDePublicationError> {
    let before = match previous {
        Some(text) => xml::inspect(text, gamelist_path)?.paths,
        None => Default::default(),
    };
    xml::inspect(after, gamelist_path)?;
    Ok(game_elements(after, gamelist_path)?
        .into_iter()
        .filter(|element| element.plain && !before.contains(&element.path))
        .map(|element| EsDePublishedEntry {
            path: element.path,
            name: element.name,
        })
        .collect())
}

/// What the game list at `gamelist_path` points at now. A missing list
/// points at nothing.
pub fn es_de_gamelist_references(
    gamelist_path: &Path,
    rom_root: Option<&Path>,
    reader: &dyn GameFileReader,
) -> Result<EsDeGamelistReferences, EsDePublicationError> {
    let unchecked = || EsDeGamelistReferences {
        unchecked: vec![UncheckedList {
            path: gamelist_path.to_path_buf(),
        }],
        ..Default::default()
    };
    // A list that cannot be read in time, or is not understood, does not
    // stop the Undo: every link it could reference (any) is kept instead,
    // and the rest of the Undo goes on. A list that does not exist points
    // at nothing.
    if let Err(error) = fs::symlink_metadata(gamelist_path)
        && error.kind() == std::io::ErrorKind::NotFound
    {
        return Ok(EsDeGamelistReferences::default());
    }
    // The file as it stood before the read and after it: a read that
    // delivered fewer (or more) bytes than the file holds, or a file that
    // was replaced or rewritten meanwhile (ES-DE saving it, say), is not a
    // complete inventory.
    let Some(before) = file_state(gamelist_path) else {
        return Ok(unchecked());
    };
    match reader.read_bounded(gamelist_path, GAMELIST_READ_MAX) {
        BoundedRead::Bytes(bytes)
            if bytes.len() as u64 != before.2 || file_state(gamelist_path) != Some(before) =>
        {
            Ok(unchecked())
        }
        // Bytes that are not text cannot be searched faithfully: unread.
        BoundedRead::Bytes(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Ok(references_of_text(&text, gamelist_path, rom_root)),
            Err(_) => Ok(unchecked()),
        },
        BoundedRead::NotChecked(_) | BoundedRead::Busy(_) => Ok(unchecked()),
    }
}

/// The other game lists beside `gamelist_path` (`<gamelists>/<system>/
/// gamelist.xml`), for a check when only that list's path is known.
/// Bounded, not following links; an error when the folder cannot be listed.
///
/// Returns the lists to read and, apart, the lists of system folders that
/// are links to other folders: ES-DE follows them, EmuWiz never does, so
/// they cannot be inspected and are to be treated as unchecked (every link
/// they could reference is kept).
#[allow(clippy::type_complexity)]
pub fn sibling_gamelists(
    gamelist_path: &Path,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), EsDePublicationError> {
    let Some(folder) = gamelist_path.parent().and_then(Path::parent) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut lists = Vec::new();
    let mut linked = Vec::new();
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((lists, linked));
        }
        Err(error) => return Err(conflict(folder, format!("cannot be listed: {error}"))),
    };
    for (count, entry) in entries.enumerate() {
        if count >= GAMELIST_FOLDERS_MAX {
            return Err(conflict(folder, "too many system folders to check"));
        }
        let system = entry
            .map_err(|error| conflict(folder, format!("cannot be listed: {error}")))?
            .path();
        let kind = fs::symlink_metadata(&system)
            .map_err(|error| conflict(&system, format!("cannot be checked: {error}")))?;
        let list = system.join("gamelist.xml");
        if list == gamelist_path {
            continue;
        }
        if kind.is_symlink() {
            linked.push(list);
        } else if kind.is_dir() {
            lists.push(list);
        }
    }
    Ok((lists, linked))
}

/// At most this many system folders are looked at in one gamelists folder.
const GAMELIST_FOLDERS_MAX: usize = 4096;

/// Every game list an ES-DE profile has, with its system's ROM folder when
/// that can be worked out (otherwise `None`, so its entries protect links by
/// file name). That is every `<home>/gamelists/<system>/gamelist.xml`,
/// bundled systems included, plus any list a custom system names elsewhere.
///
/// An error means the lists cannot be checked reliably, and the caller keeps
/// links rather than guess: the gamelists folder exists but cannot be
/// listed, a path cannot be represented, there are more folders than the
/// limit, or ES-DE keeps its lists inside the game folders
/// (`LegacyGamelistFileLocation`) and one system's game folder cannot be
/// worked out from ES-DE's own configuration.
///
/// With `LegacyGamelistFileLocation` on, ES-DE reads `gamelist.xml` in a
/// system's game folder when there is one and its usual list otherwise, so
/// both places are returned (owner 2026-12-05).
pub fn es_de_profile_gamelists(
    profile: &crate::emulator_environment::es_de::EsDeProfile,
) -> Result<Vec<(PathBuf, Option<PathBuf>)>, EsDePublicationError> {
    let mut lists: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let mut push = |path: PathBuf, root: Option<PathBuf>| {
        match lists.iter_mut().find(|(known, _)| *known == path) {
            // The same list again: keep a ROM folder if either knows it.
            Some((_, known)) => {
                if known.is_none() {
                    *known = root;
                }
            }
            None => lists.push((path, root)),
        }
    };
    let settings = &profile.settings_file.path;
    if settings.lossy {
        return Err(conflict(
            Path::new(&settings.display),
            "ES-DE's settings path cannot be read reliably",
        ));
    }
    let legacy = legacy_gamelist_location(Path::new(&settings.display))?;
    let folder = &profile.gamelists_directory.path;
    if folder.lossy {
        return Err(conflict(
            Path::new(&folder.display),
            "ES-DE's gamelists folder path cannot be read reliably",
        ));
    }
    let folder = PathBuf::from(&folder.display);
    if !mounted_as_configured_resolved(&folder) {
        return Err(conflict(
            &folder,
            "is on storage that is configured to be mounted but is not mounted now",
        ));
    }
    match fs::read_dir(&folder) {
        Ok(entries) => {
            for (count, entry) in entries.enumerate() {
                if count >= GAMELIST_FOLDERS_MAX {
                    return Err(conflict(&folder, "too many system folders to check"));
                }
                let entry = entry
                    .map_err(|error| conflict(&folder, format!("cannot be listed: {error}")))?;
                let system = entry.path();
                let kind = fs::symlink_metadata(&system)
                    .map_err(|error| conflict(&system, format!("cannot be checked: {error}")))?
                    .file_type();
                // ES-DE follows a linked system folder and reads the list
                // in it; EmuWiz never follows a link out of the profile, so
                // that list cannot be inspected and links are kept (review
                // of #779, owner ruling "cannot be located or inspected").
                if kind.is_symlink() {
                    return Err(conflict(
                        &system,
                        "is a link to another folder, so its game list cannot be checked",
                    ));
                }
                if !kind.is_dir() {
                    continue;
                }
                let root = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| matching::system_rom_root(profile, name).ok());
                push(system.join("gamelist.xml"), root);
            }
        }
        // No gamelists folder: ES-DE has written no list, but only when
        // the ES-DE folder it belongs in is there. A missing folder alone
        // proves nothing (owner 2026-12-05): the storage may be offline.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let dangling = fs::symlink_metadata(&folder).is_ok();
            let es_de_home = folder.parent();
            // The standard ~/ES-DE is described on every computer, set up or
            // not: when it is missing but the home folder that would hold it
            // is there, ES-DE was never set up there. Any other (configured)
            // ES-DE folder that is missing may be on offline storage.
            let never_set_up = || {
                use crate::emulator_environment::es_de::ProfileKind;
                profile.profile_kind == ProfileKind::Native
                    && es_de_home.is_some_and(|home| {
                        fs::symlink_metadata(home)
                            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                            && home.parent().is_some_and(storage_is_there)
                    })
            };
            if dangling || !(es_de_home.is_some_and(storage_is_there) || never_set_up()) {
                return Err(conflict(
                    &folder,
                    "is missing and the storage it belongs on is not available",
                ));
            }
        }
        Err(error) => return Err(conflict(&folder, format!("cannot be listed: {error}"))),
    }
    for locations in &profile.system_data {
        if locations.gamelist_file.path.lossy {
            return Err(conflict(
                Path::new(&locations.gamelist_file.path.display),
                "a game list path cannot be read reliably",
            ));
        }
        push(
            PathBuf::from(&locations.gamelist_file.path.display),
            matching::system_rom_root(profile, &locations.system_name).ok(),
        );
    }
    if legacy {
        let mut seen = std::collections::BTreeSet::new();
        for system in &profile.systems {
            let Some(name) = system.name.as_deref() else {
                return Err(conflict(
                    Path::new(&settings.display),
                    "ES-DE keeps its game lists inside the game folders \
                     (LegacyGamelistFileLocation) and one of its systems has no name",
                ));
            };
            if !seen.insert(name) {
                continue;
            }
            let unknown = |reason: String| {
                conflict(
                    Path::new(&settings.display),
                    format!(
                        "ES-DE keeps its game lists inside the game folders \
                         (LegacyGamelistFileLocation) and the game folder of \"{name}\" {reason}"
                    ),
                )
            };
            let written = matching::system_rom_path(profile, name)
                .or_else(|reason| home_based_rom_root(profile, name).ok_or(reason))
                .map_err(|reason| unknown(format!("cannot be worked out: {reason}")))?;
            let root = match fs::symlink_metadata(&written) {
                // ES-DE defines far more systems than anyone has folders
                // for. A folder that is not there holds no list, but only
                // when the storage it would be on is there (owner
                // 2026-12-05): a missing folder alone proves nothing.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if written.parent().is_some_and(storage_is_there) {
                        continue;
                    }
                    return Err(unknown(format!(
                        "is missing and the storage it belongs on ({}) is not available",
                        written.parent().unwrap_or(&written).display()
                    )));
                }
                Err(error) => return Err(unknown(format!("cannot be checked: {error}"))),
                Ok(_) => match fs::canonicalize(&written) {
                    Ok(root) if root.is_dir() => root,
                    _ => return Err(unknown("cannot be opened as a folder".to_string())),
                },
            };
            // A game folder that is a mount point (or below one) that is not
            // mounted is an empty or stale folder: a missing or leftover
            // list there proves nothing (review of #779).
            if !mounted_as_configured(&written) || !mounted_as_configured(&root) {
                return Err(unknown(
                    "is on storage that is configured to be mounted but is not mounted now"
                        .to_string(),
                ));
            }
            push(root.join("gamelist.xml"), Some(root));
        }
    }
    Ok(lists)
}

/// Whether the folder that should hold a missing folder is itself there: it
/// can be listed and holds something. An empty or missing parent is what an
/// unmounted drive looks like, so it does not count.
///
/// A folder that is a configured mount point, or lies below one, that is not
/// mounted now does not count either, even if leftover files are in it.
fn storage_is_there(parent: &Path) -> bool {
    mounted_as_configured_resolved(parent)
        && fs::read_dir(parent).is_ok_and(|mut entries| matches!(entries.next(), Some(Ok(_))))
}

/// [`mounted_as_configured`] for `path` as written and, when it exists, for
/// where its links lead: a folder that is a link onto an unmounted drive
/// is on that drive (review of #779).
fn mounted_as_configured_resolved(path: &Path) -> bool {
    mounted_as_configured(path)
        && fs::canonicalize(path)
            .ok()
            .is_none_or(|real| mounted_as_configured(&real))
}

/// False when `path` is, or lies below, a mount point configured in
/// `/etc/fstab` or an `/etc/systemd/system/*.mount` unit that is not in the
/// current mount table, or when the mount table cannot be read. Local reads
/// of small system files only; nothing is mounted, listed or waited for.
#[cfg(target_os = "linux")]
fn mounted_as_configured(path: &Path) -> bool {
    #[cfg(test)]
    if let Some((mountinfo, configured)) = MOUNT_TABLES_FOR_TEST.with(|t| t.borrow().clone()) {
        return mounted_as_configured_in(path, Some(&mountinfo), &configured);
    }
    let read = |path: &str| {
        use std::io::Read;
        let mut text = String::new();
        fs::File::open(path)
            .and_then(|file| file.take(MOUNT_TABLE_MAX_BYTES).read_to_string(&mut text))
            .map(|_| text)
    };
    let mountinfo = read("/proc/self/mountinfo").ok();
    let mut configured = match read("/etc/fstab") {
        Ok(text) => fstab_targets(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return false,
    };
    if let Ok(units) = fs::read_dir("/etc/systemd/system") {
        for unit in units.flatten().take(MOUNT_UNITS_MAX) {
            let name = unit.file_name();
            if !name.to_str().is_some_and(|name| name.ends_with(".mount")) {
                continue;
            }
            let Some(text) = unit.path().to_str().and_then(|p| read(p).ok()) else {
                return false;
            };
            configured.extend(unit_target(&text));
        }
    }
    mounted_as_configured_in(path, mountinfo.as_deref(), &configured)
}

#[cfg(not(target_os = "linux"))]
fn mounted_as_configured(_path: &Path) -> bool {
    true
}

#[cfg(test)]
thread_local! {
    /// Test seam: a fake mount table (mountinfo text, configured targets).
    pub(super) static MOUNT_TABLES_FOR_TEST: std::cell::RefCell<Option<(String, Vec<PathBuf>)>> =
        const { std::cell::RefCell::new(None) };
}

const MOUNT_TABLE_MAX_BYTES: u64 = 4 * 1024 * 1024;
const MOUNT_UNITS_MAX: usize = 4096;

/// [`mounted_as_configured`] on given tables. `None` mountinfo: unreadable.
pub(super) fn mounted_as_configured_in(
    path: &Path,
    mountinfo: Option<&str>,
    configured: &[PathBuf],
) -> bool {
    let Some(mountinfo) = mountinfo else {
        return false;
    };
    let mounted: std::collections::BTreeSet<PathBuf> = mountinfo
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|field| PathBuf::from(unescape_mount_field(field)))
        .collect();
    configured
        .iter()
        .filter(|target| target.as_path() != Path::new("/") && path.starts_with(target))
        .all(|target| mounted.contains(target))
}

/// Mount points named in fstab text (absolute, not swap or `none`).
fn fstab_targets(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let _spec = fields.next()?;
            let target = unescape_mount_field(fields.next()?);
            let kind = fields.next().unwrap_or_default();
            (target.starts_with('/') && kind != "swap").then(|| PathBuf::from(target))
        })
        .collect()
}

/// `Where=` of a systemd mount unit.
fn unit_target(text: &str) -> Option<PathBuf> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("Where="))
        .map(str::trim)
        .find(|target| target.starts_with('/'))
        .map(PathBuf::from)
}

/// fstab and mountinfo write space, tab, newline and backslash as `\ooo`.
fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let value =
                (bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + (bytes[i + 3] - b'0');
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A system's game folder when ES-DE's `ROMDirectory` is its home-based
/// default (unset, or `~/...`), which is how a stock ES-DE is set up. Only
/// for the ordinary `~/ES-DE` profile, where the home folder is the one that
/// holds `ES-DE`; any other profile, or anything unusual, is `None` and the
/// caller keeps links.
fn home_based_rom_root(
    profile: &crate::emulator_environment::es_de::EsDeProfile,
    system: &str,
) -> Option<PathBuf> {
    use crate::emulator_environment::es_de::ProfileKind;
    if profile.profile_kind != ProfileKind::Native
        || profile.home_directory.path.lossy
        || profile.settings_file.path.lossy
    {
        return None;
    }
    let mut definitions = profile
        .systems
        .iter()
        .filter(|s| s.name.as_deref() == Some(system));
    let raw = definitions.next()?.rom_path_raw.as_deref()?;
    if definitions.any(|s| s.rom_path_raw.as_deref() != Some(raw)) {
        return None;
    }
    let rest = raw.strip_prefix("%ROMPATH%")?.trim_start_matches('/');
    let plain = |part: &str| {
        !part.contains('%')
            && Path::new(part)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
    };
    if rest.is_empty() || !plain(rest) {
        return None;
    }
    let user_home = Path::new(&profile.home_directory.path.display).parent()?;
    let settings = Path::new(&profile.settings_file.path.display);
    let text = match fs::read(settings) {
        Ok(bytes) if bytes.len() as u64 <= SETTINGS_MAX_BYTES => String::from_utf8(bytes).ok()?,
        Ok(_) => return None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    let mut lines = text
        .lines()
        .filter(|line| line.contains("\"ROMDirectory\""));
    let base = match (lines.next(), lines.next()) {
        (None, _) => user_home.join("ROMs"),
        (Some(line), None) => {
            let value = line.split("value=\"").nth(1)?.split('"').next()?;
            match value.trim_end_matches('/') {
                "" | "~" if value.is_empty() => user_home.join("ROMs"),
                value => {
                    let below = value.strip_prefix("~/")?;
                    if below.contains('&') || !plain(below) {
                        return None;
                    }
                    user_home.join(below)
                }
            }
        }
        _ => return None,
    };
    Some(base.join(rest))
}

/// Whether ES-DE's settings turn on `LegacyGamelistFileLocation`. A missing
/// settings file means the default (off); one that cannot be read is an
/// error, since where the lists live is then unknown.
fn legacy_gamelist_location(settings: &Path) -> Result<bool, EsDePublicationError> {
    use std::io::Read;
    let mut bytes = Vec::new();
    match fs::File::open(settings) {
        Ok(file) => {
            file.take(SETTINGS_MAX_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| conflict(settings, format!("cannot be read: {error}")))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(conflict(settings, format!("cannot be read: {error}"))),
    }
    if bytes.len() as u64 > SETTINGS_MAX_BYTES {
        return Err(conflict(settings, "too large to check"));
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.lines().any(|line| {
        line.contains("\"LegacyGamelistFileLocation\"") && line.contains("value=\"true\"")
    }))
}

const SETTINGS_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Applies a reviewed removal. The list as it was is first saved to
/// `backup_path`; the write is refused if the list changed since the review.
pub fn apply_es_de_gamelist_removal(
    removal: &EsDeGamelistRemoval,
    backup_path: &Path,
) -> Result<(), EsDePublicationError> {
    let path = &removal.gamelist_path;
    let (Some(previous), Some(new)) = (&removal.previous_content, &removal.new_content) else {
        return Ok(());
    };
    let _lock = PublicationLock::acquire(path)?;
    if has_unresolved_es_de_gamelist_recovery(path) {
        return Err(EsDePublicationError::UnresolvedRecovery {
            recovery_path: es_de_gamelist_recovery_path(path),
        });
    }
    removal
        .evidence
        .verify_before(path, &removal.previous_content)?;
    crate::atomic_write_text(backup_path, previous)
        .map_err(|e| conflict(backup_path, e.to_string()))?;
    removal
        .evidence
        .verify_before(path, &removal.previous_content)?;
    crate::atomic_write_text(path, new).map_err(|e| conflict(path, e.to_string()))?;
    if read_current(path)?.as_deref() != Some(new.as_str()) {
        return Err(conflict(
            path,
            "game list changed while it was being written; the copy from before is kept",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::OpenOptionsExt;

    fn entry(path: &str, name: &str) -> EsDePublishedEntry {
        EsDePublishedEntry {
            path: path.into(),
            name: name.into(),
        }
    }

    const BEFORE: &str = "<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>./Mine.chd</path>\n\t\t<name>Mine</name>\n\t\t<playcount>4</playcount>\n\t</game>\n\t<folder>\n\t\t<path>./sub</path>\n\t</folder>\n</gameList>\n";

    fn published(extra: &str) -> String {
        BEFORE.replace("</gameList>", &format!("{extra}</gameList>"))
    }

    const A: &str =
        "\t<game>\n\t\t<path>/links/A &amp; B.chd</path>\n\t\t<name>A &amp; B</name>\n\t</game>\n";
    const C: &str = "\t<game>\n\t\t<path>/links/C.chd</path>\n\t\t<name>C</name>\n\t</game>\n";

    #[test]
    fn undo_removes_only_untouched_entries_and_restores_the_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("gamelist.xml");
        fs::write(&list, published(&format!("{A}{C}"))).unwrap();
        let added = [
            entry("/links/A & B.chd", "A & B"),
            entry("/links/C.chd", "C"),
        ];
        let removal = plan_es_de_gamelist_removal(&list, &added).unwrap();
        assert_eq!(removal.removed.len(), 2);
        assert!(removal.changed_since.is_empty() && removal.already_gone.is_empty());
        // Planning writes nothing.
        assert_eq!(
            fs::read_to_string(&list).unwrap(),
            published(&format!("{A}{C}"))
        );
        let backup = dir.path().join("before-undo.xml");
        apply_es_de_gamelist_removal(&removal, &backup).unwrap();
        assert_eq!(fs::read_to_string(&list).unwrap(), BEFORE);
        assert_eq!(
            fs::read_to_string(&backup).unwrap(),
            published(&format!("{A}{C}"))
        );
    }

    #[test]
    fn an_entry_changed_since_is_kept_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("gamelist.xml");
        // ES-DE rewrote A with a play count; C was deleted by the person.
        let edited = "    <game>\n        <path>/links/A &amp; B.chd</path>\n        <name>A &amp; B</name>\n        <playcount>1</playcount>\n    </game>\n";
        fs::write(&list, published(edited)).unwrap();
        let added = [
            entry("/links/A & B.chd", "A & B"),
            entry("/links/C.chd", "C"),
        ];
        let removal = plan_es_de_gamelist_removal(&list, &added).unwrap();
        assert!(removal.removed.is_empty());
        assert_eq!(removal.changed_since, ["/links/A & B.chd"]);
        assert_eq!(removal.already_gone, ["/links/C.chd"]);
        assert!(!removal.changes_the_list());
        apply_es_de_gamelist_removal(&removal, &dir.path().join("b.xml")).unwrap();
        assert_eq!(fs::read_to_string(&list).unwrap(), published(edited));
        assert!(!dir.path().join("b.xml").exists());
    }

    #[test]
    fn a_renamed_or_reindented_entry_is_judged_by_content_not_layout() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("gamelist.xml");
        // Same two fields, different indentation: still EmuWiz's entry.
        let reindented = "  <game>\n    <path>/links/C.chd</path>\n    <name>C</name>\n  </game>\n";
        // Name edited by the person: theirs now.
        let renamed = "\t<game>\n\t\t<path>/links/D.chd</path>\n\t\t<name>My D</name>\n\t</game>\n";
        fs::write(&list, published(&format!("{reindented}{renamed}"))).unwrap();
        let added = [entry("/links/C.chd", "C"), entry("/links/D.chd", "D")];
        let removal = plan_es_de_gamelist_removal(&list, &added).unwrap();
        assert_eq!(removal.removed, ["/links/C.chd"]);
        assert_eq!(removal.changed_since, ["/links/D.chd"]);
        apply_es_de_gamelist_removal(&removal, &dir.path().join("b.xml")).unwrap();
        assert_eq!(fs::read_to_string(&list).unwrap(), published(renamed));
    }

    #[test]
    fn a_list_changed_after_the_review_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("gamelist.xml");
        fs::write(&list, published(C)).unwrap();
        let removal = plan_es_de_gamelist_removal(&list, &[entry("/links/C.chd", "C")]).unwrap();
        let later = published(&format!("{C}{A}"));
        fs::write(&list, &later).unwrap();
        assert!(apply_es_de_gamelist_removal(&removal, &dir.path().join("b.xml")).is_err());
        assert_eq!(fs::read_to_string(&list).unwrap(), later);
    }

    #[test]
    fn a_missing_list_or_a_duplicate_path_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("gamelist.xml");
        let added = [entry("/links/C.chd", "C")];
        let removal = plan_es_de_gamelist_removal(&list, &added).unwrap();
        assert_eq!(removal.already_gone, ["/links/C.chd"]);
        fs::write(&list, published(&format!("{C}{C}"))).unwrap();
        let removal = plan_es_de_gamelist_removal(&list, &added).unwrap();
        assert_eq!(removal.changed_since, ["/links/C.chd"]);
        assert!(!removal.changes_the_list());
    }

    #[test]
    fn references_cover_absolute_relative_and_unresolvable_entries() {
        let dir = tempfile::tempdir().unwrap();
        let roms = dir.path().join("roms");
        fs::create_dir_all(&roms).unwrap();
        let link = roms.join("Mine.chd");
        std::os::unix::fs::symlink("/nowhere", &link).unwrap();
        let list = dir.path().join("gamelist.xml");
        fs::write(
            &list,
            "<gameList><game><path>./Mine.chd</path></game><game><path>/abs/Other.chd</path></game><game><path>~/x/Far.chd</path></game></gameList>",
        )
        .unwrap();
        let references = es_de_gamelist_references(&list, Some(&roms), &DirectReader).unwrap();
        assert!(references.references(&link));
        assert!(references.references(Path::new("/abs/Other.chd")));
        // Not resolvable: any link of that name counts as referenced.
        assert!(references.references(Path::new("/links/Far.chd")));
        assert!(!references.references(Path::new("/links/Free.chd")));
        // Without the ROM folder, a relative entry still protects by name.
        let without_root = es_de_gamelist_references(&list, None, &DirectReader).unwrap();
        assert!(without_root.references(&link));
        // The same link through another spelling of its folder.
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&roms, &alias).unwrap();
        fs::write(
            &list,
            format!(
                "<gameList><game><path>{}</path></game></gameList>",
                alias.join("Mine.chd").display()
            ),
        )
        .unwrap();
        assert!(
            es_de_gamelist_references(&list, None, &DirectReader)
                .unwrap()
                .references(&link)
        );
        // A missing list points at nothing.
        assert!(
            !es_de_gamelist_references(&dir.path().join("none.xml"), None, &DirectReader)
                .unwrap()
                .references(&link)
        );
    }

    #[test]
    fn after_a_removal_only_the_removed_entries_stop_being_referenced() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("gamelist.xml");
        fs::write(&list, published(&format!("{A}{C}"))).unwrap();
        let removal = plan_es_de_gamelist_removal(&list, &[entry("/links/C.chd", "C")]).unwrap();
        let after = removal.references_after(None).unwrap();
        assert!(!after.references(Path::new("/links/C.chd")));
        assert!(after.references(Path::new("/links/A & B.chd")));
    }

    #[test]
    fn a_kept_sheet_keeps_the_tracks_and_discs_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let originals = dir.path().join("originals");
        let links = dir.path().join("links");
        fs::create_dir_all(&originals).unwrap();
        fs::create_dir_all(&links).unwrap();
        let files = [
            ("Game.m3u", "Game (Disc 1).cue\nGame (Disc 2).cue\n"),
            ("Game (Disc 1).cue", "FILE \"Game (Disc 1).bin\" BINARY\n"),
            ("Game (Disc 2).cue", "FILE \"GAME (DISC 2).BIN\" BINARY\n"),
            ("Game (Disc 1).bin", "x"),
            ("Game (Disc 2).bin", "x"),
            ("Other.cue", "FILE \"Other.bin\" BINARY\n"),
            ("Other.bin", "x"),
        ];
        let mut all = Vec::new();
        for (name, text) in files {
            fs::write(originals.join(name), text).unwrap();
            std::os::unix::fs::symlink(originals.join(name), links.join(name)).unwrap();
            all.push(links.join(name));
        }
        let candidates: Vec<&Path> = all.iter().map(PathBuf::as_path).collect();
        let (kept, unreadable) =
            with_companions([links.join("Game.m3u")].into(), &candidates, &DirectReader);
        assert!(unreadable.is_empty());
        let names: Vec<_> = kept
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "Game (Disc 1).bin",
                "Game (Disc 1).cue",
                "Game (Disc 2).bin",
                "Game (Disc 2).cue",
                "Game.m3u"
            ]
        );
        // A plain game file names nothing.
        let (alone, _) =
            with_companions([links.join("Other.bin")].into(), &candidates, &DirectReader);
        assert_eq!(alone.len(), 1);
    }

    // Review B2: a kept sheet that cannot be read (its storage offline)
    // keeps every link in its folder, and says which sheet.
    #[test]
    fn a_kept_sheet_that_cannot_be_read_keeps_its_whole_folder() {
        let dir = tempfile::tempdir().unwrap();
        let links = dir.path().join("links");
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(&links).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        // The sheet's target is gone, as when an archive mount is offline.
        std::os::unix::fs::symlink(dir.path().join("offline/Game.cue"), links.join("Game.cue"))
            .unwrap();
        for name in ["Game (Track 1).bin", "Game (Track 2).bin"] {
            std::os::unix::fs::symlink(dir.path().join("offline").join(name), links.join(name))
                .unwrap();
        }
        std::os::unix::fs::symlink(dir.path().join("x"), elsewhere.join("Unrelated.bin")).unwrap();
        let all = [
            links.join("Game.cue"),
            links.join("Game (Track 1).bin"),
            links.join("Game (Track 2).bin"),
            elsewhere.join("Unrelated.bin"),
        ];
        let candidates: Vec<&Path> = all.iter().map(PathBuf::as_path).collect();
        let (kept, unreadable) =
            with_companions([links.join("Game.cue")].into(), &candidates, &DirectReader);
        assert_eq!(unreadable.len(), 1);
        assert_eq!(unreadable[0].0, links.join("Game.cue"));
        assert_eq!(kept.len(), 3, "{kept:?}");
        assert!(!kept.contains(&elsewhere.join("Unrelated.bin")));
    }

    // Owner (2026-12-05): only a complete list is an inventory. Cut off
    // cleanly between two games, with a path half written, or otherwise
    // malformed, it keeps every link: the missing part could name any.
    #[test]
    fn an_incomplete_list_is_never_an_inventory() {
        let dir = tempfile::tempdir().unwrap();
        let roms = dir.path().join("roms/psx");
        fs::create_dir_all(&roms).unwrap();
        let list = dir.path().join("gamelist.xml");
        let whole = "<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>./First.chd</path>\n\t</game>\n\t<game>\n\t\t<path>./Second.chd</path>\n\t</game>\n</gameList>\n";
        // Complete and valid: holds back what it lists, frees the rest.
        fs::write(&list, whole).unwrap();
        let references = es_de_gamelist_references(&list, Some(&roms), &DirectReader).unwrap();
        assert!(references.unchecked_lists().is_empty());
        assert!(references.references(&roms.join("First.chd")));
        assert!(references.references(&roms.join("Second.chd")));
        assert!(!references.references(&roms.join("Third.chd")));

        let between_games = whole.find("\t<game>\n\t\t<path>./Second").unwrap();
        let inside_a_path = whole.find("cond.chd").unwrap();
        for (what, text) in [
            ("cut off cleanly between two games", &whole[..between_games]),
            ("cut off inside a path", &whole[..inside_a_path]),
            (
                "closing tag missing",
                whole.trim_end().trim_end_matches("</gameList>"),
            ),
            (
                "a second gameList",
                "<gameList>\n<game><path>./First.chd</path></game>\n</gameList>\n<gameList />\n",
            ),
            ("empty file", ""),
        ] {
            fs::write(&list, text).unwrap();
            let references = es_de_gamelist_references(&list, Some(&roms), &DirectReader).unwrap();
            assert_eq!(
                references.unchecked_lists(),
                std::slice::from_ref(&list),
                "{what}"
            );
            // The game only the missing end named, and one never named.
            assert!(references.references(&roms.join("Second.chd")), "{what}");
            assert!(
                references.references(Path::new("/zz9/qq8/Other.chd")),
                "{what}"
            );
        }
    }

    /// Written by ES-DE itself (3.x, a system with an alternative emulator
    /// chosen and no game metadata yet), byte for byte: the choice is its
    /// own element before the root, and the empty root has a space.
    const ES_DE_ALTERNATIVE_EMULATOR: &str = "<?xml version=\"1.0\"?>\n<alternativeEmulator>\n\t<label>Mednafen (Standalone)</label>\n</alternativeEmulator>\n<gameList />\n";

    /// Written by ES-DE 3.5.0 itself, byte for byte: an alternative
    /// emulator chosen in its menu for a system whose list has one game (a
    /// synthetic test disc).
    const ES_DE_ALTERNATIVE_EMULATOR_WITH_GAME: &str = "<?xml version=\"1.0\"?>\n<alternativeEmulator>\n\t<label>DuckStation (Standalone)</label>\n</alternativeEmulator>\n<gameList>\n\t<game>\n\t\t<path>./EmuWiz Test Disc (Europe).cue</path>\n\t\t<name>EmuWiz Test Disc</name>\n\t\t<favorite>true</favorite>\n\t</game>\n</gameList>\n";

    #[test]
    fn es_de_own_alternative_emulator_list_with_a_game_is_understood() {
        let dir = tempfile::tempdir().unwrap();
        let roms = dir.path().join("roms/psx");
        fs::create_dir_all(&roms).unwrap();
        let list = dir.path().join("gamelist.xml");
        fs::write(&list, ES_DE_ALTERNATIVE_EMULATOR_WITH_GAME).unwrap();
        let references = es_de_gamelist_references(&list, Some(&roms), &DirectReader).unwrap();
        assert!(references.unchecked_lists().is_empty());
        assert!(references.references(&roms.join("EmuWiz Test Disc (Europe).cue")));
        assert!(!references.references(&roms.join("Another Game.cue")));
        assert!(!references.references(&roms.join("DuckStation (Standalone)")));
        // Cut off anywhere, it is no longer an inventory.
        for end in [60, 110, ES_DE_ALTERNATIVE_EMULATOR_WITH_GAME.len() - 12] {
            fs::write(&list, &ES_DE_ALTERNATIVE_EMULATOR_WITH_GAME[..end]).unwrap();
            let references = es_de_gamelist_references(&list, Some(&roms), &DirectReader).unwrap();
            assert_eq!(
                references.unchecked_lists(),
                std::slice::from_ref(&list),
                "cut at {end}"
            );
        }
    }

    // Owner (2026-12-05): ES-DE's alternative-emulator layout is ordinary
    // ES-DE, so it is a complete inventory like any other list and never
    // holds an Undo back.
    #[test]
    fn es_de_alternative_emulator_lists_are_complete_inventories() {
        let dir = tempfile::tempdir().unwrap();
        let roms = dir.path().join("roms/saturn");
        fs::create_dir_all(&roms).unwrap();
        let list = dir.path().join("gamelist.xml");
        // ES-DE's own file: it lists nothing, so it holds nothing back.
        fs::write(&list, ES_DE_ALTERNATIVE_EMULATOR).unwrap();
        let references = es_de_gamelist_references(&list, Some(&roms), &DirectReader).unwrap();
        assert!(references.unchecked_lists().is_empty());
        assert!(!references.references(&roms.join("Any.chd")));

        // The same header with games, in ES-DE's layout: what it lists is
        // held, the rest is free, and the label is never read as a game.
        let with_games = ES_DE_ALTERNATIVE_EMULATOR.replace(
            "<gameList />\n",
            "<gameList>\n\t<game>\n\t\t<path>./Listed.chd</path>\n\t\t<name>Listed</name>\n\t\t<playcount>2</playcount>\n\t</game>\n\t<game>\n\t\t<path>/elsewhere/Absolute.chd</path>\n\t\t<name>Absolute</name>\n\t</game>\n</gameList>\n",
        );
        fs::write(&list, &with_games).unwrap();
        let references = es_de_gamelist_references(&list, Some(&roms), &DirectReader).unwrap();
        assert!(references.unchecked_lists().is_empty());
        assert!(references.references(&roms.join("Listed.chd")));
        assert!(references.references(Path::new("/elsewhere/Absolute.chd")));
        assert!(!references.references(&roms.join("Free.chd")));
        assert!(!references.references(&roms.join("Mednafen (Standalone)")));
    }

    // Undo takes its own entry out of such a list and leaves ES-DE's
    // header, and everything else, exactly as it was.
    #[test]
    fn undo_in_an_alternative_emulator_list_keeps_the_header_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("gamelist.xml");
        let before = ES_DE_ALTERNATIVE_EMULATOR.replace(
            "<gameList />\n",
            "<gameList>\n\t<game>\n\t\t<path>./Mine.chd</path>\n\t\t<name>Mine</name>\n\t</game>\n</gameList>\n",
        );
        let published = before.replace("</gameList>", &format!("{C}</gameList>"));
        fs::write(&list, &published).unwrap();
        let removal = plan_es_de_gamelist_removal(&list, &[entry("/links/C.chd", "C")]).unwrap();
        assert_eq!(removal.removed.len(), 1);
        apply_es_de_gamelist_removal(&removal, &dir.path().join("before-undo.xml")).unwrap();
        assert_eq!(fs::read_to_string(&list).unwrap(), before);
    }

    // The header is accepted only as ES-DE writes it, and only when the
    // whole document is complete. Everything else stays unchecked: every
    // link is kept.
    #[test]
    fn an_alternative_emulator_header_never_excuses_an_incomplete_list() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("gamelist.xml");
        let header = "<?xml version=\"1.0\"?>\n<alternativeEmulator>\n\t<label>Mednafen (Standalone)</label>\n</alternativeEmulator>\n";
        let games = "<gameList>\n\t<game>\n\t\t<path>./First.chd</path>\n\t</game>\n\t<game>\n\t\t<path>./Second.chd</path>\n\t</game>\n</gameList>\n";
        let whole = format!("{header}{games}");
        let between_games = whole.find("\t<game>\n\t\t<path>./Second").unwrap();
        for (what, text) in [
            ("cut off inside the header", whole[..40].to_string()),
            ("the header and nothing else", header.to_string()),
            (
                "cut off cleanly between two games",
                whole[..between_games].to_string(),
            ),
            (
                "cut off inside a path",
                whole[..whole.find("cond.chd").unwrap()].to_string(),
            ),
            (
                "two headers",
                format!("{header}{}{games}", &header[header.find("<alt").unwrap()..]),
            ),
            (
                "the header after the list",
                format!("{games}{}", &header[header.find("<alt").unwrap()..]),
            ),
            (
                "a game inside the header",
                whole.replace(
                    "\t<label>Mednafen (Standalone)</label>\n",
                    "\t<game><path>./Hidden.chd</path></game>\n",
                ),
            ),
            (
                "nesting inside the label",
                whole.replace("Mednafen (Standalone)", "<path>./Hidden.chd</path>"),
            ),
            (
                "an attribute on the header",
                whole.replace("<alternativeEmulator>", "<alternativeEmulator x=\"1\">"),
            ),
            (
                "another element before the list",
                whole.replace("alternativeEmulator", "somethingElse"),
            ),
        ] {
            fs::write(&list, &text).unwrap();
            let references = es_de_gamelist_references(&list, None, &DirectReader).unwrap();
            assert_eq!(
                references.unchecked_lists(),
                std::slice::from_ref(&list),
                "{what}"
            );
            assert!(
                references.references(Path::new("/zz9/qq8/Other.chd")),
                "{what}"
            );
        }
        // Whole: checked.
        fs::write(&list, &whole).unwrap();
        let references = es_de_gamelist_references(&list, None, &DirectReader).unwrap();
        assert!(references.unchecked_lists().is_empty());
    }

    /// Real-world acceptance, run by hand against COPIES of an actual
    /// ES-DE's game lists: `EMUWIZ_TEST_ES_DE_GAMELISTS=<folder of
    /// <system>/gamelist.xml copies>`. Every list ES-DE wrote must be a
    /// complete inventory. Prints structure counts only, never a game.
    #[test]
    #[ignore = "needs copies of a real ES-DE's game lists"]
    fn real_es_de_game_lists_are_all_complete_inventories() {
        let folder = std::env::var_os("EMUWIZ_TEST_ES_DE_GAMELISTS").expect("the folder of copies");
        let mut checked = 0;
        for system in fs::read_dir(folder).unwrap() {
            let list = system.unwrap().path().join("gamelist.xml");
            let Ok(text) = fs::read_to_string(&list) else {
                continue;
            };
            let system = list.parent().unwrap().file_name().unwrap().to_owned();
            let xml = xml::inspect(&text, &list)
                .unwrap_or_else(|error| panic!("{system:?} is not understood: {error}"));
            let references = es_de_gamelist_references(&list, None, &DirectReader).unwrap();
            assert!(references.unchecked_lists().is_empty(), "{system:?}");
            println!(
                "{system:?}: {} bytes, {} games, {} folders, {} other, alternative emulator: {}",
                text.len(),
                xml.games,
                xml.folders,
                xml.other_elements,
                text.contains("<alternativeEmulator>")
            );
            checked += 1;
        }
        assert!(checked > 0, "no game list found");
        println!("{checked} real game lists checked");
    }

    // A read that delivers less than the file holds, and a file rewritten
    // while it is being read, are not complete inventories either, even
    // when what arrived is itself a valid list.
    #[test]
    fn a_short_read_or_a_list_rewritten_meanwhile_keeps_every_link() {
        struct Tampering(fn(&Path) -> Vec<u8>);
        impl GameFileReader for Tampering {
            fn read_bounded(&self, path: &Path, _: u64) -> BoundedRead {
                BoundedRead::Bytes((self.0)(path))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("gamelist.xml");
        let one = "<gameList>\n<game><path>./First.chd</path></game>\n</gameList>\n";
        let two = "<gameList>\n<game><path>./First.chd</path></game>\n<game><path>./Second.chd</path></game>\n</gameList>\n";
        let second = Path::new("/roms/psx/Second.chd");
        let roms = Path::new("/roms/psx");

        // The storage hands back a shorter, valid-looking list.
        fs::write(&list, two).unwrap();
        let short = Tampering(|_| {
            b"<gameList>\n<game><path>./First.chd</path></game>\n</gameList>\n".to_vec()
        });
        let references = es_de_gamelist_references(&list, Some(roms), &short).unwrap();
        assert_eq!(references.unchecked_lists(), std::slice::from_ref(&list));
        assert!(references.references(second));

        // ES-DE saves the list (a new file moved into place) just after
        // the old one was read.
        fs::write(&list, one).unwrap();
        let rewritten = Tampering(|path| {
            let old = fs::read(path).unwrap();
            let next = path.with_extension("new");
            fs::write(&next, "<gameList>\n<game><path>./First.chd</path></game>\n<game><path>./Second.chd</path></game>\n</gameList>\n").unwrap();
            fs::rename(&next, path).unwrap();
            old
        });
        let references = es_de_gamelist_references(&list, Some(roms), &rewritten).unwrap();
        assert_eq!(references.unchecked_lists(), std::slice::from_ref(&list));
        assert!(references.references(second));

        // Rewritten in place to the same length while being read.
        fs::write(&list, one).unwrap();
        let in_place = Tampering(|path| {
            let old = fs::read(path).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            fs::write(
                path,
                String::from_utf8(old.clone())
                    .unwrap()
                    .replace("First", "Third"),
            )
            .unwrap();
            old
        });
        let references = es_de_gamelist_references(&list, Some(roms), &in_place).unwrap();
        assert_eq!(references.unchecked_lists(), std::slice::from_ref(&list));

        // Settled again: an ordinary read checks it and frees what it does
        // not list.
        let references = es_de_gamelist_references(&list, Some(roms), &DirectReader).unwrap();
        assert!(references.unchecked_lists().is_empty());
        assert!(references.references(Path::new("/roms/psx/Third.chd")));
        assert!(!references.references(second));
    }

    // Owner (2026-12-04): a list that cannot be read at all could point
    // anywhere, by an absolute or relative path: a different system's folder
    // proves nothing, so every link is kept.
    #[test]
    fn a_list_that_cannot_be_read_keeps_links_in_other_systems_folders() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("gamelists/psx");
        fs::create_dir_all(&folder).unwrap();
        let list = folder.join("gamelist.xml");
        let root = dir.path().join("roms/psx");
        let elsewhere = dir.path().join("roms/nes/Any.nes");
        fs::write(
            &list,
            format!(
                "<gameList><game><path>{}</path></game></gameList>",
                elsewhere.display()
            ),
        )
        .unwrap();
        // While it can be read, it names the link in another system's folder.
        let readable = es_de_gamelist_references(&list, Some(&root), &DirectReader).unwrap();
        assert!(readable.checked_references(&elsewhere));
        // Then it cannot be read (storage stalled, offline, unreadable):
        struct Stalled;
        impl GameFileReader for Stalled {
            fn read_bounded(&self, _: &Path, _: u64) -> BoundedRead {
                BoundedRead::NotChecked("its storage did not answer in time".into())
            }
        }
        let unread = es_de_gamelist_references(&list, Some(&root), &Stalled).unwrap();
        assert_eq!(unread.unchecked_lists(), std::slice::from_ref(&list));
        assert!(unread.references(&elsewhere), "another system's folder");
        assert_eq!(unread.unchecked_reason(&elsewhere), Some(list.as_path()));
        assert!(unread.references(&root.join("multi/Disc 1.cue")));
        assert!(unread.references(Path::new("/anywhere/else.chd")));
        // So too a list that is a folder, or not text at all.
        fs::remove_file(&list).unwrap();
        fs::create_dir(&list).unwrap();
        let folder_list = es_de_gamelist_references(&list, Some(&root), &DirectReader).unwrap();
        assert!(folder_list.references(&elsewhere));
        fs::remove_dir(&list).unwrap();
        fs::write(&list, b"<gameList>\xff\xfe</gameList>").unwrap();
        let binary = es_de_gamelist_references(&list, Some(&root), &DirectReader).unwrap();
        assert!(binary.references(&elsewhere));
    }

    /// The shared reader through this test program, as #760's own tests
    /// start it, with its own count of stuck readers and readers that stay
    /// (as the kernel keeps one a hung FUSE server holds).
    fn shared_reader() -> crate::source_availability::SourceProber {
        shared_reader_with_deadline(std::time::Duration::from_millis(400))
    }

    /// As [`shared_reader`] with the reader's own deadline given. The reader
    /// here is this whole test program started again, which on a loaded
    /// machine can take longer than a short deadline just to begin.
    fn shared_reader_with_deadline(
        deadline: std::time::Duration,
    ) -> crate::source_availability::SourceProber {
        let mut prober = crate::source_availability::SourceProber::new(
            std::env::current_exe().unwrap(),
            [
                "--exact",
                "source_availability::tests::helper_entry",
                "--nocapture",
                "--test-threads=1",
            ]
            .map(std::ffi::OsString::from)
            .to_vec(),
        )
        .with_own_ledger()
        .with_readers_the_kernel_keeps(std::time::Duration::from_millis(50));
        prober
            .environment
            .push(("EMUWIZ_SOURCE_PROBE_CHILD".into(), "1".into()));
        prober.deadline = deadline;
        prober
    }

    fn stalling(pipe: &Path) {
        let made = std::process::Command::new("mkfifo")
            .arg(pipe)
            .status()
            .unwrap();
        assert!(made.success());
    }

    // Owner (2026-12-04): against the controlled stalled-storage fixture
    // (#760's pipe nobody writes to). A game list and a sheet on storage
    // that stalls are given up at the deadline and keep their links;
    // repeated checks never hold more readers than the shared limit; and
    // once the storage answers, the same check frees the links.
    #[test]
    fn stalled_storage_keeps_links_within_the_reader_limit_and_recovers() {
        use crate::save_library::storage::Storage;
        use crate::source_availability::MAX_PER_MOUNT;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("gamelists/psx");
        let links = dir.path().join("roms/psx");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(&links).unwrap();
        let list = folder.join("gamelist.xml");
        stalling(&list);
        let sheet = links.join("Game.cue");
        stalling(&sheet);
        let track = links.join("Game (Track 1).bin");
        fs::write(&track, b"data").unwrap();
        let elsewhere = dir.path().join("roms/nes/Any.nes");

        let prober = shared_reader();
        let reader = ReadAsStorage(&prober, Storage::Remote);
        let mut busy = 0;
        for attempt in 0..4 * MAX_PER_MOUNT {
            let started = std::time::Instant::now();
            let references = es_de_gamelist_references(&list, Some(&links), &reader).unwrap();
            // Given up at the shared reader's own deadline for a file of up
            // to this size, never held for ever.
            assert!(
                started.elapsed()
                    < prober.read_deadline(GAMELIST_READ_MAX as usize)
                        + std::time::Duration::from_secs(5),
                "attempt {attempt} was held up: {:?}",
                started.elapsed()
            );
            assert_eq!(references.unchecked_lists(), std::slice::from_ref(&list));
            assert!(references.references(&elsewhere));
            assert!(
                prober.stuck() <= MAX_PER_MOUNT,
                "attempt {attempt}: {} readers",
                prober.stuck()
            );
            if matches!(
                reader.read_bounded(&list, GAMELIST_READ_MAX),
                BoundedRead::Busy(_)
            ) {
                busy += 1;
            }
            assert!(prober.stuck() <= MAX_PER_MOUNT);
        }
        assert!(
            busy > 0,
            "the limit was reached and said so, as a retry-later answer"
        );
        // A sheet that cannot be read keeps every candidate in its folder.
        let candidates = [sheet.as_path(), track.as_path()];
        let (kept, unreadable) = with_companions([sheet.clone()].into(), &candidates, &reader);
        assert!(kept.contains(&track));
        assert_eq!(unreadable.len(), 1);
        // The sheet is in another folder than the list. Where the mount
        // table cannot place a path, each folder has its own budget (the
        // shared reader's `budget_of`); where it can, both share the
        // mount's. Either way every budget is held to its own limit, and
        // all of them together within the process-wide cap.
        let budgets = prober.readers_per_budget();
        assert!(
            budgets.iter().all(|&readers| readers <= MAX_PER_MOUNT),
            "readers per budget: {budgets:?}"
        );
        assert_eq!(budgets.iter().sum::<usize>(), prober.stuck());
        assert!(prober.stuck() <= crate::source_availability::MAX_ALIVE);

        // The storage answers: the waiting readers end and are let go...
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while prober.stuck() > 0 {
            for pipe in [&list, &sheet] {
                // A writer lets a waiting reader's open finish; none waiting
                // makes this open fail at once instead of blocking.
                let _ = std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(pipe);
            }
            assert!(std::time::Instant::now() < until, "readers still counted");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // ...and with real files there, the same check frees the links. The
        // storage is answering now, so the reader is given time to start: it
        // is this test program again, and a loaded machine can take longer
        // than the stalled phase's 400 ms to begin it. Nothing is loosened
        // that the stalled phase proved (it kept its short deadline, above);
        // this phase proves the check recovers, with the answer still
        // required in full.
        let prober = shared_reader_with_deadline(std::time::Duration::from_secs(30));
        let reader = ReadAsStorage(&prober, Storage::Remote);
        fs::remove_file(&list).unwrap();
        fs::write(&list, "<gameList></gameList>\n").unwrap();
        fs::remove_file(&sheet).unwrap();
        fs::write(&sheet, "FILE \"Game (Track 1).bin\" BINARY\n").unwrap();
        let references = es_de_gamelist_references(&list, Some(&links), &reader).unwrap();
        assert!(references.unchecked_lists().is_empty());
        assert!(!references.references(&elsewhere));
        let (kept, unreadable) = with_companions([sheet.clone()].into(), &candidates, &reader);
        assert!(unreadable.is_empty());
        assert!(kept.contains(&track), "named by the sheet that now reads");
        assert_eq!(prober.stuck(), 0);
    }

    #[test]
    fn entries_added_are_the_plain_games_new_in_the_published_list() {
        let path = Path::new("/es/gamelist.xml");
        let after = published(&format!("{A}{C}"));
        let added = entries_added(Some(BEFORE), &after, path).unwrap();
        assert_eq!(
            added,
            [
                entry("/links/A & B.chd", "A & B"),
                entry("/links/C.chd", "C")
            ]
        );
        // Without a list before, every plain entry is new; "Mine" has a play
        // count, so it was never one of EmuWiz's.
        assert_eq!(entries_added(None, &after, path).unwrap().len(), 2);
    }

    #[test]
    fn the_record_accumulates_per_list_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        assert_eq!(read_es_de_publication_record(dir.path(), id).unwrap(), None);
        let path = es_de_publication_record_path(dir.path(), id).unwrap();
        let record = EsDePublicationRecord {
            version: RECORD_VERSION,
            lists: vec![EsDePublishedList {
                gamelist_path: "/es/gamelists/psx/gamelist.xml".into(),
                added: vec![entry("/links/C.chd", "C")],
            }],
        };
        fs::write(&path, serde_json::to_string(&record).unwrap()).unwrap();
        assert_eq!(
            read_es_de_publication_record(dir.path(), id).unwrap(),
            Some(record)
        );
        fs::write(&path, "{\"version\":99,\"lists\":[]}").unwrap();
        assert!(read_es_de_publication_record(dir.path(), id).is_err());
    }
}
