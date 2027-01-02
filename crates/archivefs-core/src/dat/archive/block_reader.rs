//! Reads a file in blocks for a decoder that asks for a few bytes at a time.
//!
//! `sevenz-rust2` sets the position before every read, and its LZMA decoder
//! reads single bytes: given the file itself, each of them was a call to the
//! system (a 6 GB disc in an older 7z would have taken hours). A `BufReader`
//! does not help, as it forgets its buffer whenever the position is set. Some
//! archives (BCJ2) read four streams in turn, so several blocks are kept.

use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom};
use std::os::unix::fs::FileExt;

const BLOCK_BYTES: usize = 64 * 1024;
const KEPT_BLOCKS: usize = 8;

#[derive(Default)]
struct Block {
    start: u64,
    /// Shorter than a block only at the end of the file or before a part that
    /// could not be read.
    data: Vec<u8>,
    used: u64,
}

pub(super) struct BlockReader {
    file: File,
    at: u64,
    blocks: [Block; KEPT_BLOCKS],
    latest: usize,
    uses: u64,
}

impl BlockReader {
    pub(super) fn new(file: File) -> Self {
        Self {
            file,
            at: 0,
            blocks: Default::default(),
            latest: 0,
            uses: 0,
        }
    }

    fn read_file(&self, into: &mut [u8], at: u64) -> Result<usize> {
        #[cfg(test)]
        FILE_READS.with(|reads| reads.set(reads.get() + 1));
        self.file.read_at(into, at)
    }

    fn holds(&self, block: usize) -> bool {
        let block = &self.blocks[block];
        self.at
            .checked_sub(block.start)
            .is_some_and(|inside| inside < block.data.len() as u64)
    }

    /// Reads the block the position is in, in place of the one not used for
    /// the longest time.
    fn fill(&mut self) -> Result<usize> {
        let oldest = (0..KEPT_BLOCKS)
            .min_by_key(|block| self.blocks[*block].used)
            .unwrap_or(0);
        let start = self.at - self.at % BLOCK_BYTES as u64;
        let mut data = std::mem::take(&mut self.blocks[oldest].data);
        data.resize(BLOCK_BYTES, 0);
        let mut filled = 0;
        while filled < BLOCK_BYTES {
            match self.read_file(&mut data[filled..], start + filled as u64) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(why) if why.kind() == ErrorKind::Interrupted => {}
                // What lies before a part that cannot be read is still given.
                Err(_) if start + filled as u64 > self.at => break,
                Err(why) => return Err(why),
            }
        }
        data.truncate(filled);
        self.blocks[oldest] = Block {
            start,
            data,
            used: 0,
        };
        Ok(oldest)
    }
}

impl Read for BlockReader {
    fn read(&mut self, into: &mut [u8]) -> Result<usize> {
        if into.is_empty() {
            return Ok(0);
        }
        let held = if self.holds(self.latest) {
            Some(self.latest)
        } else {
            (0..KEPT_BLOCKS).find(|block| self.holds(*block))
        };
        let block = match held {
            Some(block) => block,
            None if into.len() >= BLOCK_BYTES => {
                let read = self.read_file(into, self.at)?;
                self.at += read as u64;
                return Ok(read);
            }
            None => self.fill()?,
        };
        if !self.holds(block) {
            return Ok(0);
        }
        self.latest = block;
        self.uses += 1;
        let block = &mut self.blocks[block];
        block.used = self.uses;
        let rest = &block.data[(self.at - block.start) as usize..];
        let read = rest.len().min(into.len());
        into[..read].copy_from_slice(&rest[..read]);
        self.at += read as u64;
        Ok(read)
    }
}

impl Seek for BlockReader {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
            SeekFrom::End(by) => self.file.metadata()?.len().checked_add_signed(by),
        };
        self.at = at.ok_or_else(|| Error::from(ErrorKind::InvalidInput))?;
        Ok(self.at)
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread's readers read from their files.
    pub(super) static FILE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_read_in_blocks_gives_the_same_bytes_in_any_order() {
        let data: Vec<u8> = (0..BLOCK_BYTES * 12 + 777)
            .map(|at| (at * 31 + at / 251) as u8)
            .collect();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("made-up.bin");
        std::fs::write(&path, &data).unwrap();
        let mut plain = std::io::Cursor::new(&data);
        let mut blocks = BlockReader::new(File::open(&path).unwrap());
        let (mut step, size) = (7_u64, data.len() as u64);
        for round in 0..4000 {
            step = step.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let to = match round % 4 {
                0 => SeekFrom::Start((step >> 20) % (size + 9)),
                1 => SeekFrom::End(-(((step >> 20) % size) as i64)),
                _ => SeekFrom::Current((step >> 20) as i64 % 90),
            };
            assert_eq!(blocks.seek(to).unwrap(), plain.seek(to).unwrap());
            let wanted = if round % 97 == 0 {
                BLOCK_BYTES * 2
            } else {
                1 + round % 300
            };
            let (mut one, mut other) = (Vec::new(), Vec::new());
            Read::by_ref(&mut blocks)
                .take(wanted as u64)
                .read_to_end(&mut one)
                .unwrap();
            Read::by_ref(&mut plain)
                .take(wanted as u64)
                .read_to_end(&mut other)
                .unwrap();
            assert!(one == other, "round {round}");
        }
        assert!(blocks.seek(SeekFrom::Current(-(size as i64) * 9)).is_err());
    }

    /// Four streams read in turn, a few bytes each, as BCJ2 does.
    #[test]
    fn streams_read_in_turn_keep_their_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("made-up.bin");
        std::fs::write(&path, vec![5_u8; BLOCK_BYTES * 8]).unwrap();
        let mut blocks = BlockReader::new(File::open(&path).unwrap());
        let before = FILE_READS.with(std::cell::Cell::get);
        for at in 0..BLOCK_BYTES as u64 {
            for stream in 0..4 {
                let start = stream * 2 * BLOCK_BYTES as u64;
                blocks.seek(SeekFrom::Start(start + at)).unwrap();
                blocks.read_exact(&mut [0]).unwrap();
            }
        }
        assert_eq!(FILE_READS.with(std::cell::Cell::get) - before, 4);
    }
}
