//! Zipped NES cartridges for native Mesen 2 (contract measured against
//! Mesen 2.1.1; see the 2026-12-04 headerless NES findings).
//!
//! Mesen opens no archive and no `.unh` file. It loads a headerless file only
//! when it is named `.nes` and the CRC32 of the whole file is listed in
//! `MesenNesDB.txt` in its own profile folder; a file with an NES 2.0 header
//! skips that database. So a zipped NES game reaches Mesen in one of three
//! ways, decided at Play time on the extracted copy
//! (`zip_cartridge_stage`), never on the ZIP:
//!
//! 1. The member carries its own iNES header: launched as it is, held to the
//!    shared iNES/NES 2.0 parser like a loose `.nes`.
//! 2. **Native**: headerless, its CRC32 is in the bound profile's
//!    `MesenNesDB.txt`, the sizes listed there add up to the file, and the
//!    No-Intro headered catalogue (when one is configured) gives no different
//!    mapper. The headerless copy is launched unchanged.
//! 3. **Verified header**: the library holds a current verified identity for
//!    the game, and the No-Intro headered catalogue from the same pack
//!    snapshot as the catalogue that verified it lists an entry whose 16-byte
//!    header, written in front of the member, gives exactly the entry's
//!    SHA-256. The copy is rewritten as header + member under the same name
//!    (saves follow the name). Nothing is synthesised or guessed: the header
//!    is the catalogue's own, and the result must hash to the catalogue's
//!    file.
//!
//! Anything else is refused with [`MESEN_NES_NO_VERIFIED_DATA`]; RetroArch's
//! NES route stays available. `MesenNesDB.txt` is GPL-3.0 and belongs to the
//! person's Mesen install: it is read from the bound profile at run time and
//! never bundled. The original ZIP, identities, saves and metadata are never
//! touched.
use crate::dat::configured_catalogues::ConfiguredCatalogue;
use crate::dat::sources::DatSourceKind;
use crate::identity_source::hashing::Crc32;
use crate::identity_source::no_intro::NoIntroVariant;
use crate::patch_manager::MesenProfile;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;

/// The plain refusal for a zipped NES dump neither route can start.
pub const MESEN_NES_NO_VERIFIED_DATA: &str = "EmuWiz has no verified cartridge data for this NES dump, so Mesen can't start it. Choose RetroArch for this game: its NES core starts it from the archive.";
/// Mesen's own NES game database, in its profile folder.
pub const MESEN_NES_DB_FILE: &str = "MesenNesDB.txt";
const INES_MAGIC: &[u8; 4] = b"NES\x1a";
const MAX_DB_BYTES: usize = 16 << 20;
const MAX_DAT_BYTES: usize = 64 << 20;
/// Larger than any NES cartridge dump.
pub(crate) const MAX_STAGED_NES_BYTES: usize = 64 << 20;
/// How much of a DAT is read to find its `<header>`.
const DAT_HEADER_BYTES: usize = 64 << 10;

/// One `MesenNesDB.txt` row, as far as this route uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MesenNesDbEntry {
    pub mapper: u16,
    pub prg_rom_kib: u32,
    pub chr_rom_kib: u32,
}

/// Mesen's NES game database, keyed by the CRC32 of a whole headerless file.
#[derive(Debug, Clone, Default)]
pub struct MesenNesDb {
    /// `None`: listed more than once with different values, so which one
    /// Mesen applies is not established here.
    entries: HashMap<u32, Option<MesenNesDbEntry>>,
}

impl MesenNesDb {
    /// Parses the file the way Mesen 2.1.1 does (`GameDatabase::LoadGameDb`):
    /// `#` lines are comments, a row needs at least 16 comma-separated
    /// values, the first is the CRC32 in hex, then System, Board, PCB, Chip,
    /// MapperID, PrgRomSize and ChrRomSize (KiB). Rows Mesen would skip are
    /// skipped; a row whose numbers do not read is skipped too.
    pub fn parse(text: &str) -> Self {
        let mut entries: HashMap<u32, Option<MesenNesDbEntry>> = HashMap::new();
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let values: Vec<&str> = line.split(',').collect();
            if values.len() < 16 {
                continue;
            }
            let number = |value: &str| value.trim().parse::<u32>().ok();
            let (Ok(crc), Some(mapper), Some(prg), Some(chr)) = (
                u32::from_str_radix(values[0].trim(), 16),
                number(values[5]).and_then(|m| u16::try_from(m).ok()),
                number(values[6]),
                number(values[7]),
            ) else {
                continue;
            };
            let entry = MesenNesDbEntry {
                mapper,
                prg_rom_kib: prg,
                chr_rom_kib: chr,
            };
            entries
                .entry(crc)
                .and_modify(|seen| {
                    if *seen != Some(entry) {
                        *seen = None;
                    }
                })
                .or_insert(Some(entry));
        }
        Self { entries }
    }

    /// The single row for `crc`, if there is exactly one meaning for it.
    pub fn lookup(&self, crc: u32) -> Option<MesenNesDbEntry> {
        self.entries.get(&crc).copied().flatten()
    }
}

/// Reads `MesenNesDB.txt` from the bound profile folder (bounded, no
/// symlink). Mesen writes it there on its first start.
pub fn read_mesen_nes_db(profile: &MesenProfile) -> Result<MesenNesDb, String> {
    let path = profile.configuration_path.join(MESEN_NES_DB_FILE);
    let bytes = super::mesen_nes::read(&path, MAX_DB_BYTES)
        .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    let text = String::from_utf8(bytes).map_err(|_| format!("{} is not text", path.display()))?;
    Ok(MesenNesDb::parse(&text))
}

/// The bound profile's `MesenNesDB.txt` as it is now (bounded, no symlink),
/// for the private session; `None` when the profile has none. Mesen reads
/// the database in its own folder and leaves an existing one in place
/// (measured with 2.1.1), so the session is given this very copy.
pub(crate) fn mesen_nes_db_bytes(profile: &MesenProfile) -> Result<Option<Vec<u8>>, String> {
    let path = profile.configuration_path.join(MESEN_NES_DB_FILE);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        _ => {}
    }
    super::mesen_nes::read(&path, MAX_DB_BYTES)
        .map(Some)
        .map_err(|error| format!("{} could not be read: {error}", path.display()))
}

/// Whether `path` is a headerless NES file (bounded read).
pub(crate) fn is_headerless_nes(path: &Path) -> Result<bool, String> {
    super::mesen_nes::read(path, MAX_STAGED_NES_BYTES).map(|bytes| !bytes.starts_with(INES_MAGIC))
}

/// The `<header>` fields of a DAT that say what it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DatHeaderText {
    name: Option<String>,
    description: Option<String>,
    version: Option<String>,
    homepage: Option<String>,
    url: Option<String>,
}

impl DatHeaderText {
    /// The No-Intro variant of an NES (Famicom) cartridge DAT, from its own
    /// header text only; `None` for anything else.
    fn nes_no_intro_variant(&self) -> Option<NoIntroVariant> {
        let all = [&self.name, &self.description, &self.homepage, &self.url]
            .iter()
            .filter_map(|value| value.as_deref())
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        let named = format!(
            "{} {}",
            self.name.as_deref().unwrap_or(""),
            self.description.as_deref().unwrap_or("")
        )
        .to_ascii_lowercase();
        (all.contains("no-intro") && named.contains("nintendo entertainment system"))
            .then(|| NoIntroVariant::detect(&self.name, &self.description))
    }
}

fn text_of(reader: &mut quick_xml::Reader<&[u8]>, end: &[u8]) -> Option<String> {
    use quick_xml::events::Event;
    let mut text = String::new();
    loop {
        match reader.read_event().ok()? {
            Event::Text(value) => text.push_str(&value.decode().ok()?),
            Event::GeneralRef(value) => {
                let name = value.decode().ok()?;
                match name.as_ref() {
                    "amp" => text.push('&'),
                    "lt" => text.push('<'),
                    "gt" => text.push('>'),
                    "quot" => text.push('"'),
                    "apos" => text.push('\''),
                    other => {
                        // Numeric references only; nothing a DTD defines.
                        let code = match other.strip_prefix("#x") {
                            Some(hex) => u32::from_str_radix(hex, 16).ok(),
                            None => other.strip_prefix('#').and_then(|d| d.parse().ok()),
                        };
                        text.push(code.and_then(char::from_u32)?);
                    }
                }
            }
            Event::End(tag) if tag.name().as_ref() == end => return Some(text),
            Event::Eof => return None,
            _ => {}
        }
    }
}

/// The `<header>` of a Logiqx DAT held in `bytes` (which may be only the
/// start of the file).
fn dat_header(bytes: &[u8]) -> Option<DatHeaderText> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(bytes);
    let mut header = DatHeaderText::default();
    let mut inside = false;
    loop {
        match reader.read_event().ok()? {
            Event::Start(tag) => {
                let name = tag.name().as_ref().to_vec();
                match name.as_slice() {
                    b"header" => inside = true,
                    b"game" | b"machine" => return None,
                    field if inside => {
                        let value = text_of(&mut reader, field);
                        match field {
                            b"name" => header.name = value,
                            b"description" => header.description = value,
                            b"version" => header.version = value,
                            b"homepage" => header.homepage = value,
                            b"url" => header.url = value,
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            Event::End(tag) if tag.name().as_ref() == b"header" => return Some(header),
            Event::Eof => return None,
            _ => {}
        }
    }
}

/// The start of a configured catalogue file (enough for its header).
fn catalogue_header(catalogue: &ConfiguredCatalogue) -> Option<DatHeaderText> {
    (catalogue.kind == DatSourceKind::File)
        .then(|| header_at(&catalogue.path))
        .flatten()
}

/// The `<header>` of the DAT file at `path`, from its first 64 KiB only.
fn header_at(path: &Path) -> Option<DatHeaderText> {
    use std::io::Read;
    let safe =
        crate::safe_read::open_bounded_read(path, &crate::safe_read::TrustedRoots::none()).ok()?;
    let mut bytes = Vec::new();
    safe.into_file()
        .take(DAT_HEADER_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    dat_header(&bytes)
}

/// The No-Intro headered NES catalogue from the same pack snapshot as
/// `verified`, the catalogue that verified the game: the one headered NES
/// catalogue whose `<version>` equals the verified one's, or else the one in
/// the same folder. Two candidates, or none, is no answer.
pub fn headered_nes_catalogue_for(
    verified: &ConfiguredCatalogue,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> Option<ConfiguredCatalogue> {
    let verified_header = catalogue_header(verified)?;
    if !matches!(
        verified_header.nes_no_intro_variant(),
        Some(NoIntroVariant::Headerless | NoIntroVariant::Headered)
    ) {
        return None;
    }
    let headered: Vec<(&ConfiguredCatalogue, DatHeaderText)> = catalogues
        .values()
        .filter(|catalogue| catalogue.sha256.is_some())
        .filter_map(|catalogue| Some((catalogue, catalogue_header(catalogue)?)))
        .filter(|(_, header)| header.nes_no_intro_variant() == Some(NoIntroVariant::Headered))
        .collect();
    let single = |found: Vec<&ConfiguredCatalogue>| match found.as_slice() {
        [one] => Some((*one).clone()),
        _ => None,
    };
    let by_version = verified_header.version.as_deref().and_then(|version| {
        single(
            headered
                .iter()
                .filter(|(_, header)| header.version.as_deref() == Some(version))
                .map(|(catalogue, _)| *catalogue)
                .collect(),
        )
    });
    by_version.or_else(|| {
        single(
            headered
                .iter()
                .filter(|(catalogue, _)| catalogue.path.parent() == verified.path.parent())
                .map(|(catalogue, _)| *catalogue)
                .collect(),
        )
    })
}

/// The one No-Intro headered NES catalogue configured, when there is exactly
/// one: used only to find a mapper Mesen's database disagrees with.
pub fn sole_headered_nes_catalogue(
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> Option<ConfiguredCatalogue> {
    let found: Vec<&ConfiguredCatalogue> = catalogues
        .values()
        .filter(|catalogue| catalogue.sha256.is_some())
        .filter(|catalogue| {
            catalogue_header(catalogue).and_then(|header| header.nes_no_intro_variant())
                == Some(NoIntroVariant::Headered)
        })
        .collect();
    match found.as_slice() {
        [one] => Some((*one).clone()),
        _ => None,
    }
}

/// One headered catalogue entry: the file it describes is `header` followed
/// by the headerless cartridge data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderedNesEntry {
    pub size: u64,
    /// Lower-case hex.
    pub sha256: String,
    pub header: [u8; 16],
}

/// The entries of a No-Intro headered NES catalogue, read at Play time from
/// bytes that hash to the catalogue's recorded SHA-256.
#[derive(Debug, Clone, Default)]
pub struct HeaderedNesDat {
    entries: Vec<HeaderedNesEntry>,
}

/// A rom `header` attribute: 16 hex bytes (spaces allowed) that begin with
/// the iNES magic.
fn header_bytes(text: &str) -> Option<[u8; 16]> {
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.len() != 32 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut header = [0_u8; 16];
    for (index, byte) in header.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16).ok()?;
    }
    header.starts_with(INES_MAGIC).then_some(header)
}

fn attribute(tag: &quick_xml::events::BytesStart<'_>, name: &[u8]) -> Option<String> {
    let value = tag.try_get_attribute(name).ok().flatten()?;
    let text = std::str::from_utf8(&value.value).ok()?;
    quick_xml::escape::unescape(text)
        .ok()
        .map(|value| value.into_owned())
}

impl HeaderedNesDat {
    /// Every `<rom>` that states a size, a SHA-256 and a usable 16-byte
    /// `header`. A DAT whose own header is not a No-Intro headered NES
    /// catalogue is refused.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        use quick_xml::events::Event;
        let header = dat_header(bytes).ok_or("the catalogue has no readable header")?;
        if header.nes_no_intro_variant() != Some(NoIntroVariant::Headered) {
            return Err("the catalogue is not a No-Intro headered NES catalogue".into());
        }
        let mut reader = quick_xml::Reader::from_reader(bytes);
        let mut entries = Vec::new();
        loop {
            match reader
                .read_event()
                .map_err(|error| format!("the catalogue is not valid XML: {error}"))?
            {
                Event::Start(tag) | Event::Empty(tag) if tag.name().as_ref() == b"rom" => {
                    let size = attribute(&tag, b"size").and_then(|s| s.trim().parse().ok());
                    let sha256 = attribute(&tag, b"sha256")
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()));
                    let header = attribute(&tag, b"header").and_then(|h| header_bytes(&h));
                    if let (Some(size), Some(sha256), Some(header)) = (size, sha256, header) {
                        entries.push(HeaderedNesEntry {
                            size,
                            sha256,
                            header,
                        });
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        Ok(Self { entries })
    }

    /// The entry that describes exactly `header + member`: same size and the
    /// same SHA-256. Several entries naming the same bytes are one answer.
    pub fn entry_for(&self, member: &[u8]) -> Option<&HeaderedNesEntry> {
        let size = member.len() as u64 + 16;
        let mut digests: HashMap<[u8; 16], String> = HashMap::new();
        self.entries
            .iter()
            .filter(|entry| entry.size == size)
            .find(|entry| {
                let digest = digests.entry(entry.header).or_insert_with(|| {
                    let mut hasher = Sha256::new();
                    hasher.update(entry.header);
                    hasher.update(member);
                    hex(&hasher.finalize())
                });
                *digest == entry.sha256
            })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Reads a configured catalogue whole and holds it to its recorded SHA-256.
pub fn load_headered_nes_dat(catalogue: &ConfiguredCatalogue) -> Result<HeaderedNesDat, String> {
    let expected = catalogue
        .sha256
        .as_deref()
        .filter(|_| catalogue.kind == DatSourceKind::File)
        .ok_or("the headered NES catalogue has no recorded content digest")?;
    let bytes = super::mesen_nes::read(&catalogue.path, MAX_DAT_BYTES)
        .map_err(|error| format!("the headered NES catalogue could not be read: {error}"))?;
    if !sha256_hex(&bytes).eq_ignore_ascii_case(expected) {
        return Err("the headered NES catalogue changed since it was checked".into());
    }
    HeaderedNesDat::parse(&bytes)
}

/// What the library and the configured catalogues say about a zipped NES
/// game at Play time.
#[derive(Debug, Clone, Default)]
pub struct MesenNesCatalogueEvidence {
    /// The library holds a current, single, verified catalogue match.
    pub library_verified: bool,
    /// The No-Intro headered NES catalogue to use: from the same pack
    /// snapshot as the verifying catalogue, or (unverified) the only one
    /// configured. `None` when there is no unambiguous one.
    pub headered_catalogue: Option<ConfiguredCatalogue>,
}

/// [`MesenNesCatalogueEvidence`] for `zip` from this process's library
/// catalogue (opened read-only) and configured DATs.
pub fn mesen_nes_catalogue_evidence(zip: &Path) -> MesenNesCatalogueEvidence {
    let (Ok(database), Ok(config)) = (
        crate::default_database_path(),
        crate::dat::sources::default_dat_sources_config_path(),
    ) else {
        return MesenNesCatalogueEvidence::default();
    };
    mesen_nes_catalogue_evidence_at(zip, &database, &config)
}

/// [`mesen_nes_catalogue_evidence`] with explicit locations. Hashes only the
/// catalogues that matter: the ones this game's saved checks came from and
/// the configured No-Intro headered NES catalogues (found by their header).
pub fn mesen_nes_catalogue_evidence_at(
    zip: &Path,
    database: &Path,
    dat_sources_config: &Path,
) -> MesenNesCatalogueEvidence {
    use crate::dat::sources::{DatSourceRegistry, load_dat_sources_config_from};
    let config = load_dat_sources_config_from(dat_sources_config).unwrap_or_default();
    let (registry, _) = DatSourceRegistry::from_config(&config);
    let mut wanted: std::collections::HashSet<String> = registry
        .entries()
        .iter()
        .filter(|entry| entry.enabled && entry.kind == DatSourceKind::File)
        .filter(|entry| {
            header_at(&entry.path).and_then(|header| header.nes_no_intro_variant())
                == Some(NoIntroVariant::Headered)
        })
        .map(|entry| entry.id.clone())
        .collect();
    let database = crate::Database::open_read_only(database).ok();
    let archive_id = database
        .as_ref()
        .and_then(|db| db.find_archive_id_by_absolute_path(zip).ok().flatten());
    if let (Some(db), Some(id)) = (&database, archive_id)
        && let Ok(mut sources) = db.saved_dat_result_sources()
    {
        wanted.extend(sources.remove(&id).unwrap_or_default());
    }
    let catalogues = crate::dat::configured_catalogues::load_configured_catalogues_among(
        dat_sources_config,
        Some(&wanted),
    );
    let verified = database
        .as_ref()
        .zip(archive_id)
        .and_then(|(db, id)| db.verified_dat_name_for_archive(id, &catalogues).ok());
    let chosen_by_person = |source: &str| {
        let saved = database
            .as_ref()
            .zip(archive_id)
            .and_then(|(db, id)| db.library_dat_identity_for_item(id, source).ok());
        saved
            .flatten()
            .is_some_and(|saved| saved.person_choice.is_some())
    };
    evidence_of(verified, chosen_by_person, &catalogues)
}

/// What the saved checks of a game say about starting it. A MAME software list
/// gives no file name, but it verified the game all the same; it belongs to
/// no pack with a headered catalogue.
fn evidence_of(
    verified: Option<crate::database::VerifiedDatName>,
    chosen_by_person: impl Fn(&str) -> bool,
    catalogues: &std::collections::HashMap<String, ConfiguredCatalogue>,
) -> MesenNesCatalogueEvidence {
    use crate::database::{SOFTWARE_LIST_NAMES_NO_FILE, VerifiedDatName};
    match verified {
        Some(VerifiedDatName::Usable { dat_source_id, .. })
            if !chosen_by_person(&dat_source_id) =>
        {
            MesenNesCatalogueEvidence {
                library_verified: true,
                headered_catalogue: catalogues
                    .get(&dat_source_id)
                    .and_then(|verified| headered_nes_catalogue_for(verified, catalogues)),
            }
        }
        Some(VerifiedDatName::NotUsable(why)) if why == SOFTWARE_LIST_NAMES_NO_FILE => {
            MesenNesCatalogueEvidence {
                library_verified: true,
                headered_catalogue: None,
            }
        }
        _ => MesenNesCatalogueEvidence {
            library_verified: false,
            headered_catalogue: sole_headered_nes_catalogue(catalogues),
        },
    }
}

/// How the extracted file Mesen is given was arrived at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MesenNesRoute {
    /// The member carries its own iNES header.
    AsStored,
    /// Headerless and named by Mesen's own database.
    Native,
    /// The verified catalogue's header written in front of the member.
    VerifiedHeader {
        header: [u8; 16],
        /// Of the whole headered file, from the catalogue.
        headered_sha256: String,
    },
}

/// Chooses the route for the extracted bytes `staged` (see the module
/// documentation). Pure: reads nothing.
pub fn decide_mesen_nes_route(
    staged: &[u8],
    db: Option<&MesenNesDb>,
    dat: Option<&HeaderedNesDat>,
    library_verified: bool,
) -> Result<MesenNesRoute, String> {
    if staged.starts_with(INES_MAGIC) {
        return Ok(MesenNesRoute::AsStored);
    }
    let dat_entry = dat.and_then(|dat| dat.entry_for(staged));
    let dat_mapper = dat_entry
        .and_then(|entry| crate::nes_header_evidence::parse_ines_header(&entry.header))
        .map(|fact| fact.mapper);
    let mut crc = Crc32::new();
    crc.update(staged);
    let native = db
        .and_then(|db| db.lookup(crc.finish()))
        .is_some_and(|row| {
            (u64::from(row.prg_rom_kib) + u64::from(row.chr_rom_kib)) * 1024 == staged.len() as u64
                && (dat_entry.is_none() || dat_mapper == Some(row.mapper))
        });
    if native {
        return Ok(MesenNesRoute::Native);
    }
    match dat_entry {
        Some(entry) if library_verified => Ok(MesenNesRoute::VerifiedHeader {
            header: entry.header,
            headered_sha256: entry.sha256.clone(),
        }),
        _ => Err(MESEN_NES_NO_VERIFIED_DATA.into()),
    }
}

/// Re-checks a headerless extracted file at spawn time: still headerless,
/// listed once in the bound profile's database, and the sizes listed there
/// add up to the file.
pub fn check_native_staged_nes(path: &Path, profile: &MesenProfile) -> Result<(), String> {
    let bytes = super::mesen_nes::read(path, MAX_STAGED_NES_BYTES)?;
    if bytes.starts_with(INES_MAGIC) {
        return Err("the extracted game file is no longer headerless".into());
    }
    let db = read_mesen_nes_db(profile)?;
    let mut crc = Crc32::new();
    crc.update(&bytes);
    match db.lookup(crc.finish()) {
        Some(row)
            if (u64::from(row.prg_rom_kib) + u64::from(row.chr_rom_kib)) * 1024
                == bytes.len() as u64 =>
        {
            Ok(())
        }
        _ => Err(MESEN_NES_NO_VERIFIED_DATA.into()),
    }
}

/// Re-checks a file built by the verified-header route at spawn time: the
/// whole file hashes to the catalogue's headered file and the cartridge data
/// after the header to the authorized game key.
pub fn check_verified_header_staged_nes(
    path: &Path,
    headered_sha256: &str,
    game_key: &str,
) -> Result<(), String> {
    let bytes = super::mesen_nes::read(path, MAX_STAGED_NES_BYTES)?;
    if bytes.len() <= 16 || !sha256_hex(&bytes).eq_ignore_ascii_case(headered_sha256) {
        return Err("the extracted game file does not match the verified catalogue entry".into());
    }
    if !sha256_hex(&bytes[16..]).eq_ignore_ascii_case(game_key) {
        return Err("the cartridge data is not the authorized game".into());
    }
    Ok(())
}

/// Replaces the extracted headerless copy at `staged` with `header + member`
/// under the same name, inside the private staging folder only, and accepts
/// the result only if it hashes to `headered_sha256`.
#[cfg(unix)]
pub fn write_verified_header(
    staged: &Path,
    member: &[u8],
    header: &[u8; 16],
    headered_sha256: &str,
) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if !crate::zip_cartridge_stage::is_staged_copy(staged) {
        return Err("the game file is not in EmuWiz's private launch folder".into());
    }
    // Only this launch's own extracted copy is replaced; the folder is
    // private (0700) and removed with the copy.
    std::fs::remove_file(staged)
        .map_err(|error| format!("the extracted copy could not be replaced: {error}"))?;
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(staged)
        .map_err(|error| format!("could not create the game file: {error}"))?;
    out.write_all(header)
        .and_then(|()| out.write_all(member))
        .map_err(|error| format!("could not write the game file: {error}"))?;
    out.sync_all().ok();
    drop(out);
    let written = super::mesen_nes::read(staged, MAX_STAGED_NES_BYTES)?;
    if !sha256_hex(&written).eq_ignore_ascii_case(headered_sha256) {
        return Err(
            "the game file built with the catalogue's header does not match the catalogue, so it was refused"
                .into(),
        );
    }
    Ok(())
}

/// Readiness for a zipped NES game before Play, from the ZIP's central
/// directory and the profile's `MesenNesDB.txt` only (nothing is extracted):
/// `Ok` when Play can be offered (Play decides again from the extracted
/// file), otherwise the reason.
pub fn zipped_mesen_nes_preview(
    zip: &Path,
    profile: &MesenProfile,
    library_verified: bool,
) -> Result<(), String> {
    let file =
        crate::game_identity::open_read_only_regular(zip, &crate::safe_read::TrustedRoots::none())?;
    let mut archive =
        crate::zip_open::open_zip(file).map_err(|error| format!("invalid ZIP: {error}"))?;
    let member = crate::zip_cartridge_select::select_zip_cartridge_member(
        &mut archive,
        crate::game_identity::IdentityPlatform::Nes,
        &mut 0,
    )
    .map_err(|(_, message)| message)?;
    match member.format {
        "nes" => Ok(()),
        "unh" => {
            let crc = archive
                .by_index_raw(member.index)
                .map_err(|error| error.to_string())?
                .crc32();
            let listed = read_mesen_nes_db(profile)
                .ok()
                .and_then(|db| db.lookup(crc))
                .is_some_and(|row| {
                    (u64::from(row.prg_rom_kib) + u64::from(row.chr_rom_kib)) * 1024
                        == member.declared
                });
            if listed || library_verified {
                Ok(())
            } else {
                Err(MESEN_NES_NO_VERIFIED_DATA.into())
            }
        }
        _ => Err("Mesen can only be given a cartridge (.nes) from an archive; FDS and UNIF archives start in RetroArch.".into()),
    }
}

/// The extracted file of a zipped NES game and the route that prepared it.
#[derive(Debug)]
pub struct StagedMesenNes {
    pub staged: crate::zip_cartridge_stage::StagedCartridge,
    pub route: MesenNesRoute,
}

#[cfg(test)]
mod tests;
