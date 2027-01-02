//! Test images: a WHDLoad install as a hard-disk image, as real collections
//! hold them.

fn put16(v: &mut [u8], at: usize, n: u16) {
    v[at..at + 2].copy_from_slice(&n.to_be_bytes());
}
fn put32(v: &mut [u8], at: usize, n: u32) {
    v[at..at + 4].copy_from_slice(&n.to_be_bytes());
}

/// A WHDLoad slave of structure version 13, which names its game, its
/// publisher line and its install version inside.
pub(crate) fn named_whdload_slave(name: &str, copyright: &str, info: &str) -> Vec<u8> {
    let mut code = vec![0_u8; 46];
    code[..4].copy_from_slice(&[0x70, 0xff, 0x4e, 0x75]);
    code[4..12].copy_from_slice(b"WHDLOADS");
    put16(&mut code, 12, 13);
    put32(&mut code, 16, 524_288);
    put16(&mut code, 24, 44);
    code[44..46].copy_from_slice(&[0x4e, 0x75]);
    for (field, text) in [(36, name), (38, copyright), (40, info)] {
        let at = code.len() as u16;
        put16(&mut code, field, at);
        code.extend_from_slice(text.as_bytes());
        code.push(0);
    }
    while !code.len().is_multiple_of(4) {
        code.push(0);
    }
    let longs = (code.len() / 4) as u32;
    let mut out = Vec::new();
    for n in [0x3f3_u32, 0, 1, 0, 0, longs, 0x3e9, longs] {
        out.extend_from_slice(&n.to_be_bytes());
    }
    out.extend_from_slice(&code);
    out.extend_from_slice(&0x3f2_u32.to_be_bytes());
    out
}

/// The shape of the hard-disk images in a real WHDLoad collection: one old
/// file system from byte 0 (no partition table) with `game.slave` at the
/// top. One data block, so the slave must fit in 488 bytes.
pub(crate) fn flat_whdload_hdf(slave: &[u8]) -> Vec<u8> {
    const BLOCKS: usize = 128;
    const ROOT: usize = 64;
    assert!(slave.len() <= 488);
    fn checksum(block: &mut [u8]) {
        let mut sum = 0_u32;
        for offset in (0..512).step_by(4) {
            if offset != 20 {
                sum = sum.wrapping_add(u32::from_be_bytes(
                    block[offset..offset + 4].try_into().unwrap(),
                ));
            }
        }
        put32(block, 20, (sum as i32).wrapping_neg() as u32);
    }
    let mut image = vec![0_u8; BLOCKS * 512];
    image[..4].copy_from_slice(b"DOS\0");
    put32(&mut image, 8, ROOT as u32);
    {
        let root = &mut image[ROOT * 512..(ROOT + 1) * 512];
        put32(root, 0, 2);
        put32(root, 12, 72);
        put32(root, 24, 10);
        root[0x1B0] = 4;
        root[0x1B1..0x1B5].copy_from_slice(b"Game");
        put32(root, 508, 1);
        checksum(root);
    }
    {
        let header = &mut image[10 * 512..11 * 512];
        let name = b"game.slave";
        put32(header, 0, 2);
        put32(header, 4, 10);
        put32(header, 8, 1);
        put32(header, 16, 11);
        put32(header, 24 + 71 * 4, 11);
        put32(header, 0x144, slave.len() as u32);
        header[0x1B0] = name.len() as u8;
        header[0x1B1..0x1B1 + name.len()].copy_from_slice(name);
        put32(header, 0x1F4, ROOT as u32);
        put32(header, 0x1FC, (-3_i32) as u32);
        checksum(header);
    }
    {
        let data = &mut image[11 * 512..12 * 512];
        put32(data, 0, 8);
        put32(data, 4, 10);
        put32(data, 8, 1);
        put32(data, 12, slave.len() as u32);
        data[24..24 + slave.len()].copy_from_slice(slave);
        checksum(data);
    }
    image
}

/// Puts the checksum of one block right after a change to it.
pub(crate) fn seal(image: &mut [u8], block: usize) {
    let block = &mut image[block..block + 512];
    block[20..24].fill(0);
    let sum = block.chunks_exact(4).fold(0_u32, |sum, long| {
        sum.wrapping_add(u32::from_be_bytes(long.try_into().unwrap()))
    });
    block[20..24].copy_from_slice(&sum.wrapping_neg().to_be_bytes());
}

/// The same image with no `.slave` file in it.
pub(crate) fn flat_hdf_without_slave() -> Vec<u8> {
    const HEADER: usize = 10 * 512;
    let mut image = flat_whdload_hdf(&named_whdload_slave("Game", "", ""));
    image[HEADER + 0x1B1..HEADER + 0x1BB].copy_from_slice(b"game.other");
    seal(&mut image, HEADER);
    image
}
