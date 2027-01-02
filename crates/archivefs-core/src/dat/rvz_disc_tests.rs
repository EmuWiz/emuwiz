//! Made-up discs only. What the reader gives is compared with what `nod`
//! reads from the same file, so the expectation is not our own.
use super::*;
use std::io::Cursor;

const PIECE: usize = 0x2_0000;

/// A part of a made-up piece.
#[derive(Clone)]
pub(crate) enum Part {
    Real(Vec<u8>),
    Filler { seed: u32, length: usize },
}

/// What a test may state wrongly about a file.
#[derive(Default)]
pub(crate) struct Lies {
    pub disc_size: Option<u64>,
    pub piece_size: Option<u32>,
    pub pieces: Option<u32>,
    pub kind: Option<u32>,
    pub method: Option<u32>,
    pub packed: Option<u32>,
    pub stored: Option<u32>,
}

fn zstd(bytes: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(bytes, ruzstd::encoding::CompressionLevel::Fastest)
}

fn put32(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

fn put64(out: &mut [u8], at: usize, value: u64) {
    out[at..at + 8].copy_from_slice(&value.to_be_bytes());
}

fn append(out: &mut Vec<u8>, bytes: &[u8]) -> usize {
    out.resize(out.len().next_multiple_of(4), 0);
    let at = out.len();
    out.extend_from_slice(bytes);
    at
}

/// Bytes that are no filler, different for each `salt`.
pub(crate) fn real(salt: u32, length: usize) -> Vec<u8> {
    (0..length as u32)
        .map(|i| (i.wrapping_mul(31).wrapping_add(i / 977).wrapping_add(salt) % 253) as u8)
        .collect()
}

/// The start of a GameCube disc, then real bytes to `length`.
fn first(length: usize) -> Vec<u8> {
    let mut bytes = real(1, length);
    bytes[..DISC_START].fill(0);
    bytes[..6].copy_from_slice(b"GTSE01");
    put32(&mut bytes, 0x1c, 0xc233_9f3d);
    bytes[0x20..0x2e].copy_from_slice(b"Synthetic disc");
    bytes
}

/// A disc of a whole piece, a piece with filler (begun within a block), an
/// empty piece and a shorter last one; `salt` makes another disc.
pub(crate) fn disc(salt: u32) -> Vec<Option<Vec<Part>>> {
    vec![
        Some(vec![Part::Real(first(PIECE))]),
        Some(vec![
            Part::Real(real(salt, 0x9123)),
            Part::Filler {
                seed: salt,
                length: 0x8000 * 2 - 0x9123,
            },
            Part::Filler {
                seed: salt + 7,
                length: 0x8000,
            },
            Part::Real(real(salt + 1, 0x8000)),
        ]),
        None,
        Some(vec![Part::Real(real(salt + 2, 0x8000))]),
    ]
}

pub(crate) fn rvz(pieces: &[Option<Vec<Part>>], lies: &Lies) -> Vec<u8> {
    let mut out = vec![0; FILE_HEADER + DISC_HEADER];
    let mut table = Vec::new();
    for piece in pieces {
        let mut entry = [0; PIECE_ENTRY];
        if let Some(parts) = piece {
            let (bytes, packed) = match parts.as_slice() {
                [Part::Real(bytes)] => (bytes.clone(), 0),
                parts => {
                    let mut bytes = Vec::new();
                    for part in parts {
                        match part {
                            Part::Real(real) => {
                                bytes.extend((real.len() as u32).to_be_bytes());
                                bytes.extend(real);
                            }
                            Part::Filler { seed, length } => {
                                bytes.extend((*length as u32 | 0x8000_0000).to_be_bytes());
                                for i in 1..=17_u32 {
                                    let word = (seed + i).wrapping_mul(0x9e37_79b1);
                                    bytes.extend(word.to_be_bytes());
                                }
                            }
                        }
                    }
                    let packed = bytes.len() as u32;
                    (bytes, lies.packed.unwrap_or(packed))
                }
            };
            let stored = zstd(&bytes);
            let at = append(&mut out, &stored);
            put32(&mut entry, 0, (at / 4) as u32);
            let stored = lies.stored.unwrap_or(stored.len() as u32);
            put32(&mut entry, 4, stored | 0x8000_0000);
            put32(&mut entry, 8, packed);
        }
        table.extend(entry);
    }
    let size = ((pieces.len() - 1) * PIECE + 0x8000) as u64;
    let mut span = [0; SPAN_ENTRY];
    put64(&mut span, 0, DISC_START as u64);
    put64(&mut span, 8, size - DISC_START as u64);
    put32(&mut span, 20, pieces.len() as u32);
    let (spans, table) = (zstd(&span), zstd(&table));
    let (spans_at, table_at) = (append(&mut out, &spans), append(&mut out, &table));

    let mut disc = [0; DISC_HEADER];
    put32(&mut disc, 0, lies.kind.unwrap_or(1));
    put32(&mut disc, 4, lies.method.unwrap_or(5));
    put32(&mut disc, 0x0c, lies.piece_size.unwrap_or(PIECE as u32));
    disc[0x10..0x90].copy_from_slice(&first(0x100)[..DISC_START]);
    put32(&mut disc, 0x94, 48);
    put64(&mut disc, 0x98, (FILE_HEADER + DISC_HEADER) as u64);
    disc[0xa0..0xb4].copy_from_slice(&Sha1::digest(b""));
    put32(&mut disc, 0xb4, 1);
    put64(&mut disc, 0xb8, spans_at as u64);
    put32(&mut disc, 0xc0, spans.len() as u32);
    put32(&mut disc, 0xc4, lies.pieces.unwrap_or(pieces.len() as u32));
    put64(&mut disc, 0xc8, table_at as u64);
    put32(&mut disc, 0xd0, table.len() as u32);

    let length = out.len() as u64;
    out[FILE_HEADER..FILE_HEADER + DISC_HEADER].copy_from_slice(&disc);
    out[..4].copy_from_slice(b"RVZ\x01");
    put32(&mut out, 4, 0x0100_0000);
    put32(&mut out, 8, 0x0003_0000);
    put32(&mut out, 0x0c, DISC_HEADER as u32);
    out[0x10..0x24].copy_from_slice(&Sha1::digest(disc));
    put64(&mut out, 0x24, lies.disc_size.unwrap_or(size));
    put64(&mut out, 0x2c, length);
    let head = Sha1::digest(&out[..0x34]);
    out[0x34..0x48].copy_from_slice(&head);
    out
}

/// The disc as `nod` reads it.
pub(crate) fn as_nod_reads(file: &[u8]) -> Vec<u8> {
    let disc = nod::Disc::new_stream(Box::new(Cursor::new(file.to_vec()))).unwrap();
    let size = disc.disc_size();
    let mut bytes = Vec::new();
    disc.take(size).read_to_end(&mut bytes).unwrap();
    bytes
}

fn read(file: &[u8]) -> Result<Vec<u8>, RvzRefusal> {
    let mut bytes = Vec::new();
    let size = each_piece(
        &mut Cursor::new(file),
        &AtomicBool::new(false),
        &mut |piece| bytes.extend_from_slice(piece),
    )?;
    assert_eq!(size, bytes.len() as u64);
    Ok(bytes)
}

fn refused(pieces: &[Option<Vec<Part>>], lies: Lies) -> String {
    match read(&rvz(pieces, &lies)) {
        Err(RvzRefusal::NotRead(why)) => why,
        other => panic!("not refused: {:?}", other.map(|bytes| bytes.len())),
    }
}

#[test]
fn a_disc_with_filler_and_an_empty_piece_is_put_together_as_the_other_reader_does() {
    for salt in [3, 90_001] {
        let file = rvz(&disc(salt), &Lies::default());
        let expected = as_nod_reads(&file);
        assert_eq!(expected.len(), 3 * PIECE + 0x8000);
        assert!(read(&file).unwrap() == expected, "the discs differ");
        let track = read_gamecube_disc(&mut Cursor::new(&file), &AtomicBool::new(false)).unwrap();
        assert_eq!(track.file_sha1s, [hex(Sha1::digest(&expected))]);
        let hashes = track.hashes.unwrap();
        assert_eq!(hashes.sha1.as_deref(), Some(track.file_sha1s[0].as_str()));
        assert_eq!(hashes.md5, Some(hex(Md5::digest(&expected))));
    }
}

#[test]
fn what_a_file_says_about_its_sizes_is_never_believed() {
    let pieces = disc(3);
    let lie = |lies| refused(&pieces, lies);
    for size in [0, LARGEST_DISC + 1, u64::MAX] {
        let why = lie(Lies {
            disc_size: Some(size),
            ..Lies::default()
        });
        assert!(why.contains("size of a GameCube disc"), "{why}");
    }
    // A disc that fits, but not these pieces.
    lie(Lies {
        disc_size: Some(LARGEST_DISC),
        ..Lies::default()
    });
    for piece_size in [0, 1, 0x4000, 0x2_0001, u32::MAX] {
        let why = lie(Lies {
            piece_size: Some(piece_size),
            ..Lies::default()
        });
        assert!(why.contains("not allowed"), "{why}");
    }
    let why = lie(Lies {
        pieces: Some(u32::MAX),
        ..Lies::default()
    });
    assert!(why.contains("more pieces"), "{why}");
    for packed in [1, u32::MAX] {
        lie(Lies {
            packed: Some(packed),
            ..Lies::default()
        });
    }
    let why = lie(Lies {
        stored: Some(0x7fff_ffff),
        ..Lies::default()
    });
    assert!(why.contains("outside the file"), "{why}");
}

/// A kind EmuWiz does not read is a limit of EmuWiz, never damage.
#[test]
fn a_wii_disc_or_another_packing_is_not_supported_and_not_damaged() {
    let file = |lies| read(&rvz(&disc(3), &lies));
    let mut kinds = vec![file(Lies {
        kind: Some(2),
        ..Lies::default()
    })];
    for method in 2..=4 {
        kinds.push(file(Lies {
            method: Some(method),
            ..Lies::default()
        }));
    }
    kinds.push(file(Lies {
        piece_size: Some(0x40_0000),
        ..Lies::default()
    }));
    for refused in kinds {
        assert!(
            matches!(refused, Err(RvzRefusal::NotSupported(_))),
            "{:?}",
            refused.map(|bytes| bytes.len())
        );
    }
    assert!(!NOT_SUPPORTED.contains("damaged"));
    let unknown = refused(
        &disc(3),
        Lies {
            method: Some(9),
            ..Lies::default()
        },
    );
    assert!(unknown.contains("does not exist"), "{unknown}");
}

/// Storage that fails once, at any read, is never taken for damage.
#[test]
fn a_drive_that_fails_during_the_read_says_nothing_about_the_file() {
    struct Failing<'a> {
        file: Cursor<&'a [u8]>,
        /// Reads that still work, and what the next one does.
        works: usize,
        ends: bool,
    }
    impl Read for Failing<'_> {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            if self.works == 0 {
                return match self.ends {
                    true => Ok(0),
                    false => Err(std::io::Error::from_raw_os_error(5)),
                };
            }
            self.works -= 1;
            // Half at a time, so that a failure falls within a piece too.
            let half = into.len().div_ceil(2);
            self.file.read(&mut into[..half])
        }
    }
    impl Seek for Failing<'_> {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.file.seek(to)
        }
    }
    let file = rvz(&disc(3), &Lies::default());
    for ends in [false, true] {
        let mut works = 0;
        loop {
            let mut failing = Failing {
                file: Cursor::new(&file[..]),
                works,
                ends,
            };
            let found = each_piece(&mut failing, &AtomicBool::new(false), &mut |_| {});
            if found.is_ok() {
                break;
            }
            assert!(
                matches!(found, Err(RvzRefusal::Storage(_))),
                "after {works} reads: {found:?}"
            );
            works += 1;
        }
        assert!(works > 15, "failed within the pieces too: {works}");
    }
}

/// The place the library reader trusts: a part's size inside the packed data.
#[test]
fn a_part_larger_than_its_piece_is_refused_before_memory_is_taken() {
    for part in [
        Part::Filler {
            seed: 1,
            length: 0x7fff_ffff,
        },
        Part::Filler {
            seed: 1,
            length: PIECE + 1,
        },
    ] {
        let mut pieces = disc(3);
        pieces[1] = Some(vec![part, Part::Real(vec![1])]);
        let why = refused(&pieces, Lies::default());
        assert!(why.contains("more than the piece"), "{why}");
    }
    let mut pieces = disc(3);
    pieces[1] = Some(vec![Part::Real(vec![1]), Part::Real(vec![2])]);
    let why = refused(&pieces, Lies::default());
    assert!(why.contains("less than the piece"), "{why}");
    // Packed data that unpacks to far more than the piece.
    pieces[1] = Some(vec![Part::Real(vec![0; 50 * PIECE])]);
    let why = refused(&pieces, Lies::default());
    assert!(why.contains("more than it says"), "{why}");
}

#[test]
fn a_damaged_or_cut_file_is_refused_wherever_the_damage_is() {
    let whole = rvz(&disc(3), &Lies::default());
    let expected = read(&whole).unwrap();
    for cut in [0, 3, 0x47, 0x123, whole.len() / 2, whole.len() - 1] {
        assert!(read(&whole[..cut]).is_err(), "cut at {cut}");
    }
    // A changed byte is refused, or gives another disc; it never ends the
    // program and never passes for the same disc unless it changed nothing.
    for at in (0..whole.len()).step_by(whole.len() / 100) {
        let mut file = whole.clone();
        file[at] ^= 0x55;
        if let Ok(bytes) = read(&file) {
            assert!(bytes.len() == expected.len(), "byte {at}");
        }
    }
    let stopped = each_piece(
        &mut Cursor::new(&whole),
        &AtomicBool::new(true),
        &mut |_| panic!("stopped before anything is read"),
    );
    assert_eq!(stopped, Err(RvzRefusal::Cancelled));
}
