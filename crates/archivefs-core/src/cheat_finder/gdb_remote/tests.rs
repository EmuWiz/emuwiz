use std::collections::VecDeque;
use std::io::{Read, Write};

use archivefs_memscan::BackendError;

use super::{GdbRemote, checksum};

/// A stub played from a script: each packet sent is answered with the next
/// scripted reply (already framed by `framed`, or raw bytes).
struct Stub {
    replies: VecDeque<Vec<u8>>,
    pending: VecDeque<u8>,
    sent: Vec<String>,
    packet: Vec<u8>,
    timeout: bool,
}

fn framed(body: &[u8]) -> Vec<u8> {
    let mut out = b"+$".to_vec();
    out.extend_from_slice(body);
    out.extend_from_slice(format!("#{:02x}", checksum(body)).as_bytes());
    out
}

impl Stub {
    fn new(replies: &[&[u8]]) -> Self {
        let mut all = vec![framed(b"PacketSize=40;qXfer:features:read+")];
        all.extend(replies.iter().map(|body| framed(body)));
        Self::raw(all)
    }

    fn raw(replies: Vec<Vec<u8>>) -> Self {
        Self {
            replies: replies.into(),
            pending: VecDeque::new(),
            sent: Vec::new(),
            packet: Vec::new(),
            timeout: false,
        }
    }
}

impl Read for Stub {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.pending.pop_front() {
            Some(byte) => {
                buf[0] = byte;
                Ok(1)
            }
            None if self.timeout => Err(std::io::ErrorKind::WouldBlock.into()),
            None => Ok(0),
        }
    }
}

impl Write for Stub {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for byte in buf {
            if self.packet.is_empty() && *byte != b'$' {
                continue; // acknowledgements
            }
            self.packet.push(*byte);
            let n = self.packet.len();
            if n >= 4 && self.packet[n - 3] == b'#' {
                let body = String::from_utf8_lossy(&self.packet[1..n - 3]).into_owned();
                self.sent.push(body);
                self.packet.clear();
                if let Some(reply) = self.replies.pop_front() {
                    self.pending.extend(reply);
                }
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_read_larger_than_a_packet_is_asked_for_in_pieces_and_joined() {
    // Packet size 0x40 = 64: (64 - 16) / 2 = 24 bytes a packet.
    let first = "00".repeat(24);
    let second = "4d5a";
    let mut gdb = GdbRemote::connect(Stub::new(&[first.as_bytes(), second.as_bytes()])).unwrap();
    assert_eq!(gdb.packet_size(), 64);
    let bytes = gdb.read_memory(0x8001_0000, 26).unwrap();
    assert_eq!(bytes.len(), 26);
    assert_eq!(&bytes[24..], b"MZ");
    assert_eq!(
        gdb.stream.sent,
        ["qSupported", "m80010000,18", "m80010018,2"]
    );
}

#[test]
fn a_short_or_refused_read_returns_nothing() {
    let mut gdb = GdbRemote::connect(Stub::new(&[b"4d", b"E14", b""])).unwrap();
    assert!(matches!(
        gdb.read_memory(0x10, 2),
        Err(BackendError::Protocol(_))
    ));
    assert!(matches!(
        gdb.read_memory(0x10, 2),
        Err(BackendError::Refused(_))
    ));
    assert!(matches!(
        gdb.read_memory(0x10, 2),
        Err(BackendError::Refused(_))
    ));
}

#[test]
fn a_write_is_read_back_and_one_that_did_not_take_is_an_error() {
    let mut gdb = GdbRemote::connect(Stub::new(&[b"OK", b"5a", b"OK", b"90"])).unwrap();
    gdb.write_memory(0x8001_0002, &[0x5a]).unwrap();
    let failed = gdb.write_memory(0x8001_0002, &[0x5a]).unwrap_err();
    assert!(matches!(failed, BackendError::Protocol(_)), "{failed}");
    assert_eq!(
        gdb.stream.sent[1..],
        [
            "M80010002,1:5a",
            "m80010002,1",
            "M80010002,1:5a",
            "m80010002,1"
        ]
    );
}

#[test]
fn a_refused_write_is_not_read_back() {
    let mut gdb = GdbRemote::connect(Stub::new(&[b"E22"])).unwrap();
    assert!(matches!(
        gdb.write_memory(0x10, &[1]),
        Err(BackendError::Refused(_))
    ));
    assert_eq!(gdb.stream.sent.len(), 2);
}

#[test]
fn physical_addresses_are_only_on_once_the_stub_says_so() {
    let mut gdb = GdbRemote::connect(Stub::new(&[b"OK", b"1", b"OK", b"0", b""])).unwrap();
    gdb.set_physical(true).unwrap();
    assert!(matches!(
        gdb.set_physical(true),
        Err(BackendError::Refused(_))
    ));
    // A stub without the mode at all.
    assert!(matches!(
        gdb.set_physical(true),
        Err(BackendError::Refused(_))
    ));
}

#[test]
fn a_reply_with_a_wrong_checksum_is_asked_for_again() {
    let mut bad = framed(b"4d5a");
    let n = bad.len();
    bad[n - 1] = b'0';
    bad[n - 2] = b'0';
    // The stub sends the good one after the `-`, with no new packet from us.
    bad.extend_from_slice(&framed(b"4d5a")[1..]);
    let stub = Stub::raw(vec![framed(b"PacketSize=400"), bad]);
    let mut gdb = GdbRemote::connect(stub).unwrap();
    assert_eq!(gdb.read_memory(0, 2).unwrap(), b"MZ");
}

#[test]
fn escaped_and_run_length_replies_are_expanded() {
    // "0" then '*' with count ' ' + 3: three more "0"s; "}\x03" is '#'.
    assert_eq!(super::expand(b"0* ").unwrap(), b"0000");
    assert_eq!(super::expand(b"a}\x03b").unwrap(), b"a#b");
    assert!(super::expand(b"*!").is_err());
    assert!(super::expand(b"a}").is_err());
}

#[test]
fn silence_is_a_timeout_and_a_closed_stream_is_not_running() {
    let mut quiet = Stub::raw(Vec::new());
    quiet.timeout = true;
    assert!(matches!(
        GdbRemote::connect(quiet),
        Err(BackendError::Timeout)
    ));
    assert!(matches!(
        GdbRemote::connect(Stub::raw(Vec::new())),
        Err(BackendError::NotRunning)
    ));
}

#[test]
fn detach_falls_back_to_the_multiprocess_form() {
    let gdb = GdbRemote::connect(Stub::new(&[b"E22", b"OK"])).unwrap();
    gdb.detach().unwrap();
    let gdb = GdbRemote::connect(Stub::new(&[b"E22", b"E22"])).unwrap();
    assert!(gdb.detach().is_err());
}

#[test]
fn an_unconfirmed_stop_is_never_taken_for_stopped_and_a_resume_is_really_sent() {
    use super::super::rpcs3_backend::fake::game;
    let mut fake = game();
    fake.garble_stop = true;
    let mut gdb = GdbRemote::connect(fake).unwrap();
    gdb.resume().unwrap();
    assert!(gdb.interrupt().is_err());
    assert!(gdb.is_running(), "an unconfirmed stop counts as running");
    assert!(gdb.is_out_of_step());
    // The pretend machine did stop on the 0x03; the resume must still be sent.
    assert!(!gdb.stream().running);
    gdb.resume().unwrap();
    assert!(gdb.stream().running, "the resume was really sent");
}

#[test]
fn after_a_lost_reply_nothing_more_is_asked_on_that_connection() {
    use super::super::rpcs3_backend::fake::game;
    let mut fake = game();
    fake.lose_reply_to = Some("m");
    let mut gdb = GdbRemote::connect(fake).unwrap();
    assert!(gdb.read_memory(0x1_0000, 4).is_err());
    assert!(gdb.is_out_of_step());
    let error = gdb.read_memory(0x1_0000, 4).unwrap_err();
    assert!(format!("{error:?}").contains("out of step"), "{error:?}");
}
