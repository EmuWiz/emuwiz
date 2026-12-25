//! A steady download may take longer than the answer limit; silence may not.
//! Found in the window 2026-12-25: every update slower than 30 s was cut off.

use super::download_limits;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

const ANSWER: Duration = Duration::from_millis(600);

/// Answers one request with `total` bytes announced, sending one every
/// `pause` until `sent` are out, then stays silent until the client is gone.
fn serve(total: usize, sent: usize, pause: Duration) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/file", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let mut request = Vec::new();
        let mut byte = [0_u8; 1];
        while !request.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n\r\n").unwrap();
        for _ in 0..sent {
            std::thread::sleep(pause);
            if stream.write_all(b"x").is_err() {
                return;
            }
        }
        let _ = stream.read(&mut byte);
    });
    (url, server)
}

fn read_all(url: &str, answer: Duration) -> std::io::Result<Vec<u8>> {
    let agent = crate::http_agent::config(|b| download_limits(b, answer)).new_agent();
    let mut response = agent.get(url).call().map_err(std::io::Error::other)?;
    let mut bytes = Vec::new();
    response.body_mut().as_reader().read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[test]
fn a_steady_download_may_take_longer_than_the_answer_limit() {
    // Six bytes, 1.5 s apart, under a 3 s limit. With an answer limit ureq
    // allows only one second of silence once that limit has passed, so shorter
    // pauses would not show the fault.
    let answer = Duration::from_secs(3);
    let (url, server) = serve(6, 6, Duration::from_millis(1500));
    let started = std::time::Instant::now();
    assert_eq!(read_all(&url, answer).unwrap().len(), 6);
    assert!(started.elapsed() > answer * 2);
    server.join().unwrap();
}

#[test]
fn a_download_that_falls_silent_ends() {
    let (url, server) = serve(20, 3, Duration::from_millis(10));
    let started = std::time::Instant::now();
    assert!(read_all(&url, ANSWER).is_err());
    assert!(started.elapsed() < Duration::from_secs(15));
    server.join().unwrap();
}

#[test]
fn a_server_that_takes_the_request_and_never_answers_ends() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/file", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        // Reads until the client gives up (or 20 s pass), never replies.
        let mut buffer = [0_u8; 512];
        while stream.read(&mut buffer).is_ok_and(|n| n > 0) {}
    });
    let started = std::time::Instant::now();
    assert!(read_all(&url, ANSWER).is_err());
    assert!(started.elapsed() < Duration::from_secs(15));
    server.join().unwrap();
}
