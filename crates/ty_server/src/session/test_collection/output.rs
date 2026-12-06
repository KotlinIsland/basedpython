//! what a collection wrote, kept for `by/testCollectionOutput`: `by collect-tests` writes its own
//! staging output and pytest's standard output and error into one pipe, so what is read of it is
//! in the order it was written
//!
//! the start and the end of it are kept, [`HEAD`] and [`TAIL`] bytes of it, so a project holds no
//! more than that of its last collection however much a `conftest` prints

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::Read;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// how much of the start of what a collection writes is kept
const HEAD: usize = 16 * 1024;

/// how much of the end of what a collection writes is kept
const TAIL: usize = 240 * 1024;

/// how long a collection that has ended waits for the rest of what it wrote to be read: once the
/// processes of its tree have ended, what they wrote is in the pipe already, and the pipe is held
/// open past that only by a process that left the tree. what such a process writes until then is
/// kept with the rest, and what it writes after is read and dropped, so that it can go on writing
/// as it could where nothing read what it wrote
const DRAIN: Duration = Duration::from_millis(500);

/// the start and the end of what a collection wrote, and how much of it there was
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Output {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    /// how many bytes were written in all
    written: u64,
}

impl Output {
    /// an output that is `text`
    pub(super) fn of(text: &str) -> Output {
        let mut output = Output::default();
        output.push(text.as_bytes());
        output
    }

    fn push(&mut self, mut bytes: &[u8]) {
        self.written += bytes.len() as u64;
        let room = HEAD.saturating_sub(self.head.len());
        let (head, rest) = bytes.split_at(room.min(bytes.len()));
        self.head.extend_from_slice(head);
        bytes = rest;
        if bytes.len() >= TAIL {
            self.tail.clear();
            self.tail.extend(&bytes[bytes.len() - TAIL..]);
            return;
        }
        let over = (self.tail.len() + bytes.len()).saturating_sub(TAIL);
        self.tail.drain(..over);
        self.tail.extend(bytes);
    }

    /// the text of what was written, and whether some of it between the start and the end was
    /// cut, which is then one line saying how many bytes were: the start ends and the end starts
    /// where a character does, so no character's utf-8 is split
    pub(crate) fn text(&self) -> (String, bool) {
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        let kept = (self.head.len() + tail.len()) as u64;
        if kept == self.written {
            let mut all = self.head.clone();
            all.extend_from_slice(&tail);
            return (String::from_utf8_lossy(&all).into_owned(), false);
        }
        let head = &self.head[..character_end(&self.head)];
        let tail = &tail[character_start(&tail)..];
        let cut = self.written - (head.len() + tail.len()) as u64;
        let mut text = String::from_utf8_lossy(head).into_owned();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let _ = writeln!(text, "… {cut} bytes cut …");
        text.push_str(&String::from_utf8_lossy(tail));
        (text, true)
    }
}

/// how much of `bytes`, the start of a text cut after them, ends where a character does: all of
/// them, but a last character whose utf-8 they hold only the start of
fn character_end(bytes: &[u8]) -> usize {
    // a character's utf-8 is at most 4 bytes, the first of which is no continuation byte
    for back in 1..=bytes.len().min(4) {
        let start = bytes.len() - back;
        let lead = bytes[start];
        if is_continuation(lead) {
            continue;
        }
        let length = match lead {
            0x00..=0x7f => 1,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            _ => 4,
        };
        return if back < length { start } else { bytes.len() };
    }
    bytes.len()
}

/// where in `bytes`, the end of a text cut before them, the first character whose utf-8 they hold
/// the start of starts: after the continuation bytes of one cut, at most 3 of them
fn character_start(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take(3)
        .take_while(|byte| is_continuation(**byte))
        .count()
}

fn is_continuation(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

/// what is read of a pipe a collection writes into, on a thread of its own, to its end: a process
/// the collection started may hold it open after the collection has finished, which nothing waits
/// for, and which is not to fail to write to it
#[derive(Debug, Clone)]
pub(super) struct Capture {
    shared: Arc<(Mutex<Captured>, Condvar)>,
}

#[derive(Debug, Default)]
struct Captured {
    output: Output,
    /// whether the pipe was read to its end
    ended: bool,
    /// whether what was read was taken, after which what is read is dropped
    taken: bool,
}

impl Capture {
    /// starts reading `pipe`
    pub(super) fn start(mut pipe: impl Read + Send + 'static) -> Capture {
        let capture = Capture {
            shared: Arc::new((Mutex::new(Captured::default()), Condvar::new())),
        };
        let spawned = std::thread::Builder::new()
            .name("by:collect-output".to_owned())
            .spawn({
                let capture = capture.clone();
                move || {
                    let mut buffer = [0u8; 8192];
                    while let Ok(read @ 1..) = pipe.read(&mut buffer) {
                        let mut captured = capture.lock();
                        if !captured.taken {
                            captured.output.push(&buffer[..read]);
                        }
                    }
                    capture.lock().ended = true;
                    capture.shared.1.notify_all();
                }
            });
        if let Err(error) = spawned {
            tracing::debug!("Could not read what the test collection writes: {error}");
            capture.lock().ended = true;
        }
        capture
    }

    fn lock(&self) -> MutexGuard<'_, Captured> {
        self.shared.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// what was read, once the pipe has been read to its end, or [`DRAIN`] has passed: called once
    /// the collection's processes have ended
    pub(super) fn finish(&self) -> Output {
        let deadline = Instant::now() + DRAIN;
        let mut captured = self.lock();
        while !captured.ended {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            captured = self
                .shared
                .1
                .wait_timeout(captured, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        captured.taken = true;
        std::mem::take(&mut captured.output)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::{Capture, HEAD, Output, TAIL};

    #[test]
    fn what_fits_is_kept_whole() {
        let mut output = Output::default();
        output.push(b"one\n");
        output.push("twö\n".as_bytes());
        assert_eq!(output.text(), ("one\ntwö\n".to_owned(), false));
    }

    #[test]
    fn the_start_and_the_end_are_kept_with_a_line_between() {
        let mut output = Output::default();
        output.push(&vec![b'a'; HEAD]);
        output.push(&vec![b'b'; 1000]);
        output.push(&vec![b'c'; TAIL]);
        let (text, cut) = output.text();
        assert!(cut);
        assert_eq!(
            text,
            format!(
                "{}\n… 1000 bytes cut …\n{}",
                "a".repeat(HEAD),
                "c".repeat(TAIL)
            )
        );
    }

    #[test]
    fn a_cut_splits_no_character() {
        let mut output = Output::default();
        // a 3-byte character across the end of the start, and one across the start of the end
        output.push(&vec![b'a'; HEAD - 1]);
        output.push("€".as_bytes());
        output.push(&[b'b'; 100]);
        output.push("€".as_bytes());
        output.push(&vec![b'c'; TAIL - 1]);
        let (text, cut) = output.text();
        assert!(cut);
        assert_eq!(
            text,
            format!(
                "{}\n… 106 bytes cut …\n{}",
                "a".repeat(HEAD - 1),
                "c".repeat(TAIL - 1)
            )
        );
    }

    #[test]
    fn a_character_that_ends_the_start_is_kept() {
        let mut output = Output::default();
        output.push(&vec![b'a'; HEAD - 3]);
        output.push("€".as_bytes());
        output.push(&vec![b'b'; TAIL + 1]);
        let (text, _) = output.text();
        assert!(text.starts_with(&format!("{}€\n… 1 bytes cut …\n", "a".repeat(HEAD - 3))));
    }

    /// a process that holds the pipe after the collection has finished writes to it as it could
    /// where nothing read it, and what it writes then is not kept
    #[test]
    fn what_is_written_after_the_output_is_taken_is_read_and_dropped() -> std::io::Result<()> {
        let (reader, mut writer) = std::io::pipe()?;
        let capture = Capture::start(reader);
        writer.write_all(b"before\n")?;
        let output = capture.finish();
        // more than a pipe holds unread
        writer.write_all(&vec![b'x'; 1024 * 1024])?;
        assert_eq!(output.text(), ("before\n".to_owned(), false));
        Ok(())
    }
}
