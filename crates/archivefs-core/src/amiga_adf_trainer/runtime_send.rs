//! Sends a [`StartScript`](super::StartScript) to a running Amiberry over its
//! local control socket (a Unix socket inside EmuWiz's own runtime folder, never
//! a network port). One line out, one line back, bounded in time and size.
//!
//! A guard (`READ_MEM`) decides whether the write that follows it is made: when
//! the value read is not the expected one, or the answer cannot be understood,
//! the write is skipped, never made blind, and the rest of that trainer with it. Nothing is written to the disk image.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::runtime::{RuntimeStep, StartScript};

const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ANSWER_BYTES: u64 = 4096;

/// What happened to one trainer at this start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SentOutcome {
    /// Every write was made.
    Applied,
    /// A guard did not hold or could not be read: nothing of it was written.
    GuardNotHeld,
    /// The emulator did not answer or refused a command.
    Failed,
}

fn first_number(answer: &str) -> Option<u32> {
    answer
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|word| {
            let word = word.trim();
            if let Some(hex) = word.strip_prefix("0x").or_else(|| word.strip_prefix("0X")) {
                u32::from_str_radix(hex, 16).ok()
            } else if !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) {
                word.parse().ok()
            } else {
                None
            }
        })
}

/// What the first pass did, and what must then be kept in place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SentReport {
    pub outcomes: BTreeMap<usize, SentOutcome>,
    /// The writes to repeat while the game runs, for trainers that applied.
    pub holds: Vec<RuntimeStep>,
}

/// How often a held value is written again. The value that the jailed run
/// showed holding a counter at five.
pub const HOLD_INTERVAL: Duration = Duration::from_millis(20);

/// Keeps the held values in place until `stop` is set or the emulator goes
/// away. Opens its own connection, so the caller's thread is free.
pub fn hold_values(socket: &Path, holds: &[RuntimeStep], stop: &AtomicBool) -> Result<(), String> {
    if holds.is_empty() {
        return Ok(());
    }
    let stream = UnixStream::connect(socket)
        .map_err(|_| "Amiberry's control socket could not be reached".to_string())?;
    stream
        .set_read_timeout(Some(ANSWER_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(ANSWER_TIMEOUT)))
        .map_err(|_| "the control socket could not be set up".to_string())?;
    let mut writer = stream
        .try_clone()
        .map_err(|_| "the control socket could not be set up".to_string())?;
    let mut reader = BufReader::new(std::io::Read::take(stream, MAX_ANSWER_BYTES));
    while !stop.load(Ordering::Relaxed) {
        for hold in holds {
            writer
                .write_all(format!("{}\n", hold.amiberry_line()).as_bytes())
                .map_err(|_| "the emulator stopped answering".to_string())?;
            let mut answer = String::new();
            reader.get_mut().set_limit(MAX_ANSWER_BYTES);
            reader
                .read_line(&mut answer)
                .map_err(|_| "the emulator stopped answering".to_string())?;
            if answer.trim().is_empty() {
                return Err("the emulator stopped answering".to_string());
            }
        }
        std::thread::sleep(HOLD_INTERVAL);
    }
    Ok(())
}

/// Sends the script once. Returns the outcome per trainer index, and the
/// writes to keep repeating.
pub fn send_start_script(socket: &Path, script: &StartScript) -> Result<SentReport, String> {
    let stream = UnixStream::connect(socket)
        .map_err(|_| "Amiberry's control socket could not be reached".to_string())?;
    stream
        .set_read_timeout(Some(ANSWER_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(ANSWER_TIMEOUT)))
        .map_err(|_| "the control socket could not be set up".to_string())?;
    let mut writer = stream
        .try_clone()
        .map_err(|_| "the control socket could not be set up".to_string())?;
    let mut reader = BufReader::new(std::io::Read::take(stream, MAX_ANSWER_BYTES));
    let mut ask = |line: &str| -> Result<String, ()> {
        writer.write_all(line.as_bytes()).map_err(|_| ())?;
        writer.write_all(b"\n").map_err(|_| ())?;
        let mut answer = String::new();
        reader.get_mut().set_limit(MAX_ANSWER_BYTES);
        reader.read_line(&mut answer).map_err(|_| ())?;
        if answer.trim().is_empty() {
            return Err(());
        }
        Ok(answer)
    };
    let mut outcomes: BTreeMap<usize, SentOutcome> = BTreeMap::new();
    let mut holds: Vec<(usize, RuntimeStep)> = Vec::new();
    for (trainer, step) in &script.steps {
        let outcome = outcomes.entry(*trainer).or_insert(SentOutcome::Applied);
        if *outcome != SentOutcome::Applied {
            continue;
        }
        let Ok(answer) = ask(&step.amiberry_line()) else {
            *outcome = SentOutcome::Failed;
            continue;
        };
        match step {
            RuntimeStep::Guard { expected, .. } => {
                if first_number(&answer) != Some(*expected) {
                    *outcome = SentOutcome::GuardNotHeld;
                }
            }
            RuntimeStep::Write { .. } | RuntimeStep::Hold { .. } => {
                if answer.to_ascii_lowercase().contains("error") {
                    *outcome = SentOutcome::Failed;
                } else if matches!(step, RuntimeStep::Hold { .. }) {
                    holds.push((*trainer, step.clone()));
                }
            }
        }
    }
    let holds = holds
        .into_iter()
        .filter(|(trainer, _)| outcomes.get(trainer) == Some(&SentOutcome::Applied))
        .map(|(_, step)| step)
        .collect();
    Ok(SentReport { outcomes, holds })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amiga_adf_trainer::AmigaMemoryWidth;
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    fn fake_amiberry(
        socket: &Path,
        memory_value: &'static str,
    ) -> (std::thread::JoinHandle<()>, Arc<Mutex<Vec<String>>>) {
        let listener = UnixListener::bind(socket).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let reader = BufReader::new(stream);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let answer = if line.starts_with("READ_MEM") {
                    format!("{memory_value}\n")
                } else {
                    "OK\n".to_string()
                };
                log.lock().unwrap().push(line);
                if writer.write_all(answer.as_bytes()).is_err() {
                    break;
                }
            }
        });
        (handle, seen)
    }

    fn script() -> StartScript {
        let (address, width) = (0x1A2B4, AmigaMemoryWidth::Byte);
        StartScript {
            steps: vec![
                (
                    0,
                    RuntimeStep::Guard {
                        address,
                        width,
                        expected: 3,
                    },
                ),
                (
                    0,
                    RuntimeStep::Write {
                        address,
                        width,
                        value: 9,
                    },
                ),
            ],
            included: vec![0],
        }
    }

    #[test]
    fn a_held_guard_lets_the_write_through_and_a_failed_one_never_does() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("amiberry.sock");
        let (handle, seen) = fake_amiberry(&socket, "OK\t3");
        let outcomes = send_start_script(&socket, &script()).unwrap().outcomes;
        handle.join().unwrap();
        assert_eq!(outcomes[&0], SentOutcome::Applied);
        assert_eq!(
            *seen.lock().unwrap(),
            ["READ_MEM\t107188\t1", "WRITE_MEM\t107188\t1\t9"]
        );

        let socket = folder.path().join("second.sock");
        let (handle, seen) = fake_amiberry(&socket, "OK\t7");
        let outcomes = send_start_script(&socket, &script()).unwrap().outcomes;
        handle.join().unwrap();
        assert_eq!(outcomes[&0], SentOutcome::GuardNotHeld);
        assert_eq!(
            *seen.lock().unwrap(),
            ["READ_MEM\t107188\t1"],
            "the write is never made when the guard does not hold"
        );
    }

    #[test]
    fn an_unreadable_answer_is_treated_as_a_guard_that_did_not_hold() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("amiberry.sock");
        let (handle, seen) = fake_amiberry(&socket, "no idea");
        let outcomes = send_start_script(&socket, &script()).unwrap().outcomes;
        handle.join().unwrap();
        assert_eq!(outcomes[&0], SentOutcome::GuardNotHeld);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_held_value_is_written_again_and_again_until_told_to_stop() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("amiberry.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut writer = stream.try_clone().unwrap();
                for line in BufReader::new(stream).lines() {
                    let Ok(line) = line else { break };
                    log.lock().unwrap().push(line);
                    if writer.write_all(b"OK\n").is_err() {
                        break;
                    }
                }
            }
        });
        let hold = RuntimeStep::Hold {
            address: 0x1e0d4,
            width: AmigaMemoryWidth::Byte,
            value: 5,
        };
        let script = StartScript {
            steps: vec![(0, hold)],
            included: vec![0],
        };
        let report = send_start_script(&socket, &script).unwrap();
        assert_eq!(report.outcomes[&0], SentOutcome::Applied);
        assert_eq!(report.holds.len(), 1);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let holds = report.holds.clone();
        let path = socket.clone();
        let holder = std::thread::spawn(move || hold_values(&path, &holds, &flag));
        std::thread::sleep(Duration::from_millis(250));
        stop.store(true, Ordering::Relaxed);
        holder.join().unwrap().unwrap();
        server.join().unwrap();
        let writes = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.as_str() == "WRITE_MEM\t123092\t1\t5")
            .count();
        assert!(
            writes >= 5,
            "the value is written again and again, saw {writes}"
        );
    }

    #[test]
    fn a_missing_socket_is_a_plain_error_and_reads_no_file() {
        let folder = tempfile::tempdir().unwrap();
        let error = send_start_script(&folder.path().join("none.sock"), &script()).unwrap_err();
        assert!(error.contains("control socket"));
    }
}
