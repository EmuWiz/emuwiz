//! Made-up packages only: no real title, no key and no real content.
use super::*;

const BASE: u64 = 0x0100_AAAA_AAAA_8000;
const UPDATE: u64 = 0x0100_AAAA_AAAA_8800;
const DLC: u64 = 0x0100_AAAA_AAAA_9001;

fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut entries, mut names, mut data) = (Vec::new(), Vec::new(), Vec::new());
    for (name, content) in files {
        entries.extend((data.len() as u64).to_le_bytes());
        entries.extend((content.len() as u64).to_le_bytes());
        entries.extend((names.len() as u32).to_le_bytes());
        entries.extend([0; 4]);
        names.extend(name.as_bytes());
        names.push(0);
        data.extend(*content);
    }
    let mut all = b"PFS0".to_vec();
    all.extend((files.len() as u32).to_le_bytes());
    all.extend((names.len() as u32).to_le_bytes());
    all.extend([0; 4]);
    for part in [entries, names, data] {
        all.extend(part);
    }
    all
}

fn xml(kind: &str, id: u64) -> Vec<u8> {
    format!(
        "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<ContentMeta>\n  <Type>{kind}</Type>\n  \
         <Id>0x{id:016x}</Id>\n  <Version>65536</Version>\n  <Content>\n    <Type>Program</Type>\n    \
         <Id>00112233445566778899aabbccddeeff</Id>\n  </Content>\n</ContentMeta>"
    )
    .into_bytes()
}

fn ticket(id: u64) -> String {
    format!("{id:016x}0000000000000010.tik")
}

/// What the reader says of a file with these bytes.
fn says(bytes: &[u8]) -> Option<u64> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("made-up.nsp");
    std::fs::write(&path, bytes).unwrap();
    read_package(&path).expect("it can be opened")
}

#[test]
fn a_package_states_its_id_in_its_xml_or_by_its_ticket() {
    for (kind, id) in [
        ("Application", BASE),
        ("Patch", UPDATE),
        ("AddOnContent", DLC),
    ] {
        let stated = xml(kind, id);
        let files: [(&str, &[u8]); 2] = [("00ff.nca", b"sealed"), ("00ff.cnmt.xml", &stated)];
        assert_eq!(says(&package(&files)), Some(id), "{kind}");
        let named = ticket(id);
        let files: [(&str, &[u8]); 2] = [("00ff.nca", b"sealed"), (&named, b"ticket")];
        assert_eq!(says(&package(&files)), Some(id), "{kind} by its ticket");
    }
    assert_eq!(says(&package(&[("00ff.nca", b"sealed")])), None);
}

#[test]
fn a_package_with_several_titles_or_a_contradiction_says_nothing() {
    let (base, update) = (xml("Application", BASE), xml("Patch", UPDATE));
    assert_eq!(
        says(&package(&[("a.cnmt.xml", &base), ("b.cnmt.xml", &update)])),
        None
    );
    let (one, two) = (ticket(BASE), ticket(UPDATE));
    assert_eq!(says(&package(&[(&one, b"t"), (&two, b"t")])), None);
    // The type is not the one its ID stands for.
    let wrong = xml("Application", UPDATE);
    assert_eq!(says(&package(&[("a.cnmt.xml", &wrong)])), None);
    // A broken statement is not made up for by the ticket.
    assert_eq!(
        says(&package(&[
            ("a.cnmt.xml", b"<ContentMeta><Id>"),
            (&two, b"t")
        ])),
        None
    );
}

#[test]
fn a_hostile_or_broken_package_says_nothing_and_is_no_error() {
    let good = package(&[("a.cnmt.xml", &xml("Patch", UPDATE))]);
    assert_eq!(says(&good), Some(UPDATE));
    for length in [0, 3, 15, 16, 30, 45, good.len() - 1] {
        assert_eq!(says(&good[..length]), None, "cut at {length}");
    }
    let with = |at: usize, value: &[u8]| {
        let mut bytes = good.clone();
        bytes[at..at + value.len()].copy_from_slice(value);
        says(&bytes)
    };
    assert_eq!(with(0, b"HFS0"), None, "another kind of file");
    assert_eq!(with(4, &u32::MAX.to_le_bytes()), None, "count");
    assert_eq!(with(8, &u32::MAX.to_le_bytes()), None, "names");
    assert_eq!(with(16, &u64::MAX.to_le_bytes()), None, "offset");
    assert_eq!(with(24, &u64::MAX.to_le_bytes()), None, "size");
    assert_eq!(with(32, &u32::MAX.to_le_bytes()), None, "name offset");

    let large = vec![b' '; MOST_XML_BYTES as usize + 1];
    assert_eq!(says(&package(&[("a.cnmt.xml", &large)])), None);
    let one = xml("Patch", UPDATE);
    let many: Vec<(&str, &[u8])> = vec![("a.cnmt.xml", one.as_slice()); MOST_XML_FILES + 1];
    assert_eq!(says(&package(&many)), None);
    let many: Vec<(&str, &[u8])> = vec![("a.nca", b""); MOST_FILES as usize + 1];
    assert_eq!(says(&package(&many)), None);

    let typed = "<ContentMeta><Type>Patch</Type>";
    for text in [
        format!("<!DOCTYPE a [<!ENTITY b \"c\">]>{typed}<Id>0x{UPDATE:016x}</Id></ContentMeta>"),
        format!("{typed}<Id>&b;</Id></ContentMeta>"),
        format!("{typed}<Id>0x{UPDATE:016x}</Id><Id>0x{BASE:016x}</Id></ContentMeta>"),
        format!("{typed}<Content><Id>0x{UPDATE:016x}</Id></Content></ContentMeta>"),
        format!("{typed}<Id>0x12</Id></ContentMeta>"),
        format!("<Other><Type>Patch</Type><Id>0x{UPDATE:016x}</Id></Other>"),
    ] {
        assert_eq!(id_in_xml(text.as_bytes()), None, "{text}");
    }
}

/// A library with these files, each listed with its size and time now.
struct Place {
    dir: tempfile::TempDir,
}

impl Place {
    fn new() -> Self {
        let place = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        Connection::open(place.library())
            .unwrap()
            .execute_batch(
                "CREATE TABLE archives (id INTEGER PRIMARY KEY, absolute_path_cached BLOB UNIQUE, \
                 size_bytes INTEGER, modified_time_unix_seconds INTEGER, \
                 last_verified_missing_at TEXT)",
            )
            .unwrap();
        place
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(name)
    }

    fn library(&self) -> PathBuf {
        self.at("library.sqlite3")
    }

    /// The file is put there, or changed, and the library scanned.
    fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::MetadataExt as _;
        let path = self.at(name);
        std::fs::write(&path, bytes).unwrap();
        let now = std::fs::metadata(&path).unwrap();
        Connection::open(self.library())
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO archives (absolute_path_cached, size_bytes, \
                 modified_time_unix_seconds) VALUES (?1, ?2, ?3)",
                rusqlite::params![path.as_os_str().as_bytes(), now.len() as i64, now.mtime()],
            )
            .unwrap();
        path
    }

    fn read(&self) -> u64 {
        let time = Duration::from_secs(60);
        read_switch_contents(&self.library(), &AtomicBool::new(false), &|| false, time)
    }

    fn known(&self, path: &Path) -> Option<u64> {
        use_kept_switch_contents(&self.library());
        id_in_contents(path)
    }
}

#[test]
fn what_a_package_says_is_kept_and_read_again_only_when_the_file_changed() {
    let place = Place::new();
    let update = package(&[("a.cnmt.xml", &xml("Patch", UPDATE))]);
    let path = place.put("Made Up Game v1.4.NSP", &update);
    let silent = place.put("Silent.nsp", b"not a package");
    place.put("Other.xci", &update);
    assert_eq!(place.known(&path), None, "nothing was read yet");
    assert_eq!(place.read(), 1);
    assert_eq!(place.known(&path), Some(UPDATE));
    assert_eq!(place.known(&silent), None);
    let notes = read_notes(&place.library());
    assert_eq!(notes.len(), 2, "also that one says nothing");

    // Unchanged, neither is opened again: a note that could not come from the
    // file stays as it is.
    let mut marked = notes.clone();
    marked.get_mut(path.to_str().unwrap()).unwrap().title_id = Some(DLC);
    save_notes(&place.library(), &marked);
    assert_eq!(place.read(), 0);
    assert_eq!(place.known(&path), Some(DLC));

    // Changed: the old answer no longer stands, and the file is read again.
    let other = package(&[("longer-name.cnmt.xml", &xml("Application", BASE))]);
    place.put("Made Up Game v1.4.NSP", &other);
    assert_eq!(place.known(&path), None);
    assert_eq!(place.read(), 1);
    assert_eq!(place.known(&path), Some(BASE));

    // Damaged notes only cost reading the packages again.
    std::fs::write(notes_path(&place.library()), b"{\"version\":1,\"pack").unwrap();
    assert_eq!(place.known(&path), None);
    assert_eq!(place.read(), 1);
    assert_eq!(place.known(&path), Some(BASE));
}

#[test]
fn a_stopped_run_and_a_file_not_as_listed_leave_no_answer() {
    let place = Place::new();
    let path = place.put("a.nsp", &package(&[("a.cnmt.xml", &xml("Patch", UPDATE))]));
    let time = Duration::from_secs(60);
    let stop = AtomicBool::new(true);
    assert_eq!(
        read_switch_contents(&place.library(), &stop, &|| false, time),
        0
    );
    let go = AtomicBool::new(false);
    assert_eq!(
        read_switch_contents(&place.library(), &go, &|| true, time),
        0
    );
    // Still being copied: longer than the library has it.
    let mut longer = std::fs::read(&path).unwrap();
    longer.extend([0; 9]);
    std::fs::write(&path, longer).unwrap();
    assert_eq!(place.read(), 0);
    assert!(read_notes(&place.library()).is_empty());
}

#[test]
fn a_remote_mount_is_known_from_the_mount_table_also_through_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let table = format!(
        "1 0 8:1 / / rw - ext4 /dev/made-up rw\n2 1 0:50 / {}/away rw - nfs4 made-up:/games rw\n",
        root.display()
    );
    let storage = LinkResolver::with_table(&table, None);
    std::os::unix::fs::symlink("away/a.nsp", root.join("link.nsp")).unwrap();
    std::os::unix::fs::symlink("b.nsp", root.join("local-link.nsp")).unwrap();
    for (name, remote) in [
        ("away/a.nsp", true),
        ("link.nsp", true),
        ("b.nsp", false),
        ("local-link.nsp", false),
    ] {
        assert_eq!(
            is_on_remote_mount(&root.join(name), &storage),
            remote,
            "{name}"
        );
    }
}
