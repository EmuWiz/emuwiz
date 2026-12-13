use super::*;

const CLUSTER: usize = 2 * SECTOR;

/// A 720K ST disk with these files (`DIR\NAME.EXT`, contents). Each takes
/// one cluster; a folder takes one too.
pub(crate) fn disk(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut image = vec![0u8; 1440 * SECTOR];
    image[11..13].copy_from_slice(&512u16.to_le_bytes());
    image[13] = 2;
    image[14] = 1;
    image[16] = 2;
    image[17] = 112;
    image[19..21].copy_from_slice(&1440u16.to_le_bytes());
    image[21] = 0xf9;
    image[22] = 5;
    image[24] = 9;
    image[26] = 2;
    let root = 11 * SECTOR;
    let data = root + 7 * SECTOR;
    let mut cluster = 2usize;
    let mut used = std::collections::HashMap::from([(String::new(), 0usize)]);
    let mut homes = std::collections::HashMap::from([(String::new(), root)]);
    let mut take = |image: &mut Vec<u8>| {
        let mine = cluster;
        cluster += 1;
        // End of chain in the first FAT.
        let at = SECTOR + mine * 3 / 2;
        if mine % 2 == 1 {
            image[at] |= 0xf0;
            image[at + 1] = 0xff;
        } else {
            image[at] = 0xff;
            image[at + 1] |= 0x0f;
        }
        mine
    };
    for (path, contents) in files {
        let (folder, name) = path.rsplit_once('\\').unwrap_or(("", path));
        if !homes.contains_key(folder) {
            let mine = take(&mut image);
            let at = root + used[""] * 32;
            *used.get_mut("").unwrap() += 1;
            entry(&mut image[at..at + 32], folder, 16, mine, 0);
            homes.insert(folder.to_owned(), data + (mine - 2) * CLUSTER);
            used.insert(folder.to_owned(), 0);
        }
        let mine = take(&mut image);
        let start = data + (mine - 2) * CLUSTER;
        image[start..start + contents.len()].copy_from_slice(contents);
        let at = homes[folder] + used[folder] * 32;
        *used.get_mut(folder).unwrap() += 1;
        entry(&mut image[at..at + 32], name, 0, mine, contents.len());
    }
    image
}

fn entry(slot: &mut [u8], name: &str, kind: u8, cluster: usize, size: usize) {
    let (stem, extension) = name.split_once('.').unwrap_or((name, ""));
    slot[..11].fill(b' ');
    slot[..stem.len()].copy_from_slice(stem.as_bytes());
    slot[8..8 + extension.len()].copy_from_slice(extension.as_bytes());
    slot[11] = kind;
    slot[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    slot[28..32].copy_from_slice(&(size as u32).to_le_bytes());
}

pub(crate) fn program() -> Vec<u8> {
    let mut bytes = vec![0x60, 0x1a];
    bytes.resize(100, 7);
    bytes
}

fn start(files: &[(&str, &[u8])]) -> DiskStart {
    disk_start(Path::new("Game.ST"), &disk(files))
}

#[test]
fn exactly_one_program_is_started_wherever_it_is() {
    let prg = program();
    assert_eq!(
        start(&[("README.TXT", b"hello"), ("BJ.PRG", &prg)]),
        DiskStart::Program("BJ.PRG".into())
    );
    assert_eq!(
        start(&[("ELEVATOR\\START.PRG", &prg), ("ELEVATOR\\PIC.DAT", b"x")]),
        DiskStart::Program("ELEVATOR\\START.PRG".into())
    );
    // A name alone is not a program, and neither is an accessory.
    assert_eq!(
        start(&[("FAKE.PRG", &[1u8; 100]), ("A.ACC", &prg), ("G.TOS", &prg)]),
        DiskStart::Program("G.TOS".into())
    );
}

#[test]
fn it_never_guesses_between_several_and_never_starts_a_disk_tool() {
    let prg = program();
    let several = start(&[("BACKUP.TOS", &prg), ("CHESS.TOS", &prg)]);
    assert_eq!(
        several,
        DiskStart::Choose(vec!["BACKUP.TOS".into(), "CHESS.TOS".into()])
    );
    assert!(several.at_the_desktop(true).unwrap().contains("CHESS.TOS"));
    assert_eq!(
        start(&[("G.PRG", &prg), ("UTIL\\EDIT.PRG", &prg)]),
        DiskStart::Choose(vec!["G.PRG".into(), "UTIL\\EDIT.PRG".into()])
    );
    assert_eq!(
        start(&[("INSTALL.PRG", &prg)]),
        DiskStart::Choose(vec!["INSTALL.PRG".into()])
    );
}

#[test]
fn a_disk_that_starts_itself_is_left_alone() {
    let prg = program();
    assert_eq!(
        start(&[("AUTO\\GAME.PRG", &prg), ("SETUP.PRG", &prg)]),
        DiskStart::ByItself
    );
    assert_eq!(
        start(&[
            ("DESKTOP.INF", b"#a000000\r\n#Z 01 C:\\G.PRG@\r\n"),
            ("G.PRG", &prg)
        ]),
        DiskStart::ByItself
    );
    let mut boots = disk(&[("G.PRG", &prg)]);
    let sum = boots[..SECTOR].chunks_exact(2).fold(0u16, |s, p| {
        s.wrapping_add(u16::from_be_bytes([p[0], p[1]]))
    });
    boots[510..512].copy_from_slice(&0x1234u16.wrapping_sub(sum).to_be_bytes());
    assert_eq!(disk_start(Path::new("g.st"), &boots), DiskStart::ByItself);
    // No programs, no file system, cut short, or a format not read here.
    let one = disk(&[("G.PRG", &prg)]);
    for (name, bytes) in [
        ("g.st", disk(&[("DATA.BIN", b"x")])),
        ("g.st", vec![0u8; 737_280]),
        ("g.st", one[..700].to_vec()),
        ("g.st", Vec::new()),
        ("g.stx", one),
    ] {
        assert_eq!(disk_start(Path::new(name), &bytes), DiskStart::ByItself);
    }
}

#[test]
fn a_damaged_directory_that_leads_back_to_itself_is_given_up_at_once() {
    let prg = program();
    let mut image = disk(&[("SUB\\G.PRG", &prg)]);
    let one = DiskStart::Program("SUB\\G.PRG".into());
    assert_eq!(disk_start(Path::new("g.st"), &image), one);
    // Every other entry of the folder is the folder itself, and its cluster
    // chain leads back to itself: each visit would start thousands more.
    let folder = (11 + 7) * SECTOR;
    for slot in image[folder..folder + CLUSTER].chunks_exact_mut(32).skip(1) {
        entry(slot, "SUB", 16, 2, 0);
    }
    image[SECTOR + 3] = 2;
    image[SECTOR + 4] &= 0xf0;
    let started = std::time::Instant::now();
    assert_eq!(disk_start(Path::new("g.st"), &image), DiskStart::ByItself);
    // With files only, the chain alone would go round: the entries run out.
    for slot in image[folder..folder + CLUSTER].chunks_exact_mut(32).skip(1) {
        entry(slot, "A.TXT", 0, 3, 1);
    }
    let _ = disk_start(Path::new("g.st"), &image);
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn folders_too_deep_or_too_many_entries_are_never_half_read() {
    let prg = program();
    let mut image = disk(&[("SUB\\G.PRG", &prg)]);
    let read = |image: &[u8]| {
        let volume = Volume {
            image,
            fat: &image[SECTOR..6 * SECTOR],
            data: 18 * SECTOR,
            cluster: CLUSTER,
        };
        let mut walk = Walk {
            found: Vec::new(),
            folders: std::collections::HashSet::new(),
            entries: 0,
        };
        let whole = volume.list(&image[11 * SECTOR..18 * SECTOR], "", 0, &mut walk);
        (whole.is_some(), walk.entries)
    };
    assert_eq!(read(&image), (true, 2));
    // A chain of folders, each in the next cluster, deeper than is followed.
    for cluster in 2..12 {
        let at = (18 + (cluster - 2) * 2) * SECTOR;
        entry(&mut image[at..at + 32], "SUB", 16, cluster + 1, 0);
    }
    let (whole, entries) = read(&image);
    assert!(!whole && entries <= MAX_DEPTH + 1, "{entries}");
    // Entries without end.
    let many: Vec<u8> = std::iter::repeat_n(*b"A       TXT", MAX_ENTRIES + 1)
        .flat_map(|name| {
            let mut slot = [0u8; 32];
            slot[..11].copy_from_slice(&name);
            slot
        })
        .collect();
    let volume = Volume {
        image: &image,
        fat: &image[SECTOR..6 * SECTOR],
        data: 18 * SECTOR,
        cluster: CLUSTER,
    };
    let mut walk = Walk {
        found: Vec::new(),
        folders: std::collections::HashSet::new(),
        entries: 0,
    };
    assert!(volume.list(&many, "", 0, &mut walk).is_none());
}

#[test]
fn a_packed_disk_is_read_the_same() {
    let image = disk(&[("G.PRG", &program())]);
    let mut packed = vec![0x0e, 0x0f, 0, 9, 0, 1, 0, 0, 0, 79];
    for (number, track) in image.chunks(9 * SECTOR).enumerate() {
        if track.iter().all(|b| *b == track[0]) {
            packed.extend([0, 4, 0xe5, track[0], 0x12, 0x00]);
        } else {
            assert!(number < 4);
            packed.extend(((9 * SECTOR) as u16).to_be_bytes());
            packed.extend(track);
        }
    }
    assert_eq!(
        disk_start(Path::new("g.msa"), &packed),
        DiskStart::Program("G.PRG".into())
    );
    packed.truncate(9000);
    assert_eq!(disk_start(Path::new("g.msa"), &packed), DiskStart::ByItself);
}

#[test]
fn only_a_tos_hatari_can_drive_is_asked_and_an_older_one_says_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let tos = dir.path().join("tos.img");
    let image = disk(&[("SUB\\G.PRG", &program())]);
    let auto = |version: [u8; 2]| {
        std::fs::write(&tos, [0x60, 0x2e, version[0], version[1]]).unwrap();
        auto_argument(Path::new("g.st"), &image, &tos)
    };
    assert_eq!(auto([1, 2]), None);
    assert_eq!(auto([1, 4]).as_deref(), Some("A:\\SUB\\G.PRG"));
    assert_eq!(auto([2, 6]).as_deref(), Some("A:\\SUB\\G.PRG"));
    let one = disk_start(Path::new("g.st"), &image);
    assert_eq!(one.at_the_desktop(true), None);
    assert!(
        one.at_the_desktop(false)
            .unwrap()
            .contains("SUB, then G.PRG")
    );
}
