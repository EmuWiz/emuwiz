//! Which kind of floppy image an Amiga ZIP holds. IPF, KryoFlux recordings and
//! CAPS raw dumps are three different things: an emulator that reads one does
//! not read the others, and none of them replaces another. Reads the ZIP's
//! list of files and, for a `.raw` file, its first bytes.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskFormatKind {
    Ipf,
    KryoFlux,
    CapsRaw,
    Adf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskFormat {
    pub kind: DiskFormatKind,
    pub disks: usize,
}

impl DiskFormat {
    /// `ZIP · 3 IPF disk images`.
    pub fn line(&self) -> String {
        let (one, many) = match self.kind {
            DiskFormatKind::Ipf => ("IPF disk image", "IPF disk images"),
            DiskFormatKind::KryoFlux => (
                "disk as a KryoFlux recording",
                "disks as KryoFlux recordings",
            ),
            DiskFormatKind::CapsRaw => ("CAPS raw disk dump", "CAPS raw disk dumps"),
            DiskFormatKind::Adf => ("ADF disk image", "ADF disk images"),
        };
        format!(
            "ZIP · {} {}",
            self.disks,
            if self.disks == 1 { one } else { many }
        )
    }

    /// Its entry in [`crate::format_info`], which holds the explanation.
    pub fn info_id(&self) -> &'static str {
        match self.kind {
            DiskFormatKind::Ipf => "ipf",
            DiskFormatKind::KryoFlux => "kryoflux",
            DiskFormatKind::CapsRaw => "caps-raw",
            DiskFormatKind::Adf => "adf",
        }
    }
}

/// `Game00.0.raw` → `Game`: KryoFlux names every track and side.
fn kryoflux_disk(name: &str) -> Option<&str> {
    let stem = name.get(..name.len().checked_sub(4)?)?;
    let (rest, side) = stem.rsplit_once('.')?;
    let track = rest.get(rest.len().checked_sub(2)?..)?;
    (matches!(side, "0" | "1") && track.bytes().all(|b| b.is_ascii_digit()))
        .then(|| &rest[..rest.len() - 2])
}

/// `None` when it is no readable ZIP, or holds anything but one of the known
/// kinds: a mixture is not named as one of them.
pub fn in_zip(path: &Path) -> Option<DiskFormat> {
    if !path.extension()?.eq_ignore_ascii_case("zip") {
        return None;
    }
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
    let mut kind = None;
    let mut disks = BTreeSet::new();
    for index in 0..zip.len() {
        let file = zip.by_index_raw(index).ok()?;
        if file.is_dir() {
            continue;
        }
        let name = String::from_utf8_lossy(file.name_raw()).into_owned();
        drop(file);
        let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
        let (this, disk) = match extension.as_str() {
            "ipf" => (DiskFormatKind::Ipf, name),
            "adf" => (DiskFormatKind::Adf, name),
            "raw" => match kryoflux_disk(&name) {
                Some(disk) => (DiskFormatKind::KryoFlux, disk.to_string()),
                None => {
                    let mut start = [0u8; 4];
                    zip.by_index(index).ok()?.read_exact(&mut start).ok()?;
                    (start == *b"CAPS").then_some(())?;
                    (DiskFormatKind::CapsRaw, name)
                }
            },
            // The recording program's own notes beside the tracks.
            "txt" | "log" | "nfo" | "diz" => continue,
            _ => return None,
        };
        if kind.is_some_and(|kind| kind != this) {
            return None;
        }
        kind = Some(this);
        disks.insert(disk);
    }
    Some(DiskFormat {
        kind: kind?,
        disks: disks.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn each_preservation_format_is_named_and_a_mixture_is_not() {
        let folder = tempfile::tempdir().unwrap();
        let read = |members: &[(&str, &[u8])]| {
            let path = folder.path().join("game.zip");
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for (name, bytes) in members {
                zip.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(bytes).unwrap();
            }
            zip.finish().unwrap();
            in_zip(&path).map(|found| found.line())
        };
        assert_eq!(
            read(&[("A (Disk 1).ipf", b"CAPS"), ("A (Disk 2).ipf", b"CAPS")]).unwrap(),
            "ZIP · 2 IPF disk images"
        );
        assert_eq!(
            read(&[
                ("A(1of2)00.0.raw", b"x"),
                ("A(1of2)00.1.raw", b"x"),
                ("A(1of2)01.0.raw", b"x"),
                ("A(2of2)00.0.raw", b"x"),
            ])
            .unwrap(),
            "ZIP · 2 disks as KryoFlux recordings"
        );
        assert_eq!(
            read(&[("A (Disk 1).raw", b"CAPS and more")]).unwrap(),
            "ZIP · 1 CAPS raw disk dump"
        );
        assert_eq!(read(&[("A (Disk 1).raw", b"other bytes")]), None);
        assert_eq!(read(&[("A.ipf", b"CAPS"), ("A.adf", b"DOS")]), None);
        assert_eq!(read(&[("a.nes", b"NES")]), None);
        assert_eq!(in_zip(&folder.path().join("none.zip")), None);
    }

    #[test]
    fn every_disk_format_has_its_shared_explanation() {
        let mut names = BTreeSet::new();
        for kind in [
            DiskFormatKind::Ipf,
            DiskFormatKind::KryoFlux,
            DiskFormatKind::CapsRaw,
            DiskFormatKind::Adf,
        ] {
            let id = DiskFormat { kind, disks: 1 }.info_id();
            names.insert(crate::format_info::by_id(id).expect(id).name);
        }
        assert_eq!(names.len(), 4);
    }
}
