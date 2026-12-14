//! The RTSP transcript: every chunk the sink reads from or writes to the source,
//! escaped to one line per chunk, for debugging a session after the fact.
//!
//! The file is append-only and never holds more than `CAP` bytes. A write
//! error turns the transcript off and is logged as metadata. It never ends the
//! session. Stream media is never written here.

use std::io::Write;

/// Largest transcript file, in bytes.
pub const CAP: u64 = 1024 * 1024;
const MARKER: &str = "-- transcript stopped: 1 MiB limit --\n";
const MARKER_LEN: u64 = MARKER.len() as u64;

/// Which way a chunk went on the control connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Bytes the sink read from the source.
    FromSource,
    /// Bytes the sink wrote to the source.
    ToSource,
}

pub struct Transcript {
    out: Option<Box<dyn Write>>,
    /// Bytes in the file so far, including what was there before this run.
    written: u64,
}

impl Transcript {
    /// No transcript: nothing is recorded.
    pub fn off() -> Self {
        Self {
            out: None,
            written: 0,
        }
    }

    /// Records into `out`, which already holds `existing` bytes. A file that is
    /// already at the cap records nothing.
    pub fn new(out: Box<dyn Write>, existing: u64) -> Self {
        let fits = existing <= CAP - MARKER_LEN;
        Self {
            out: fits.then_some(out),
            written: existing,
        }
    }

    /// Appends one line for `bytes`. Stops for good at the cap, after a marker
    /// line, and on the first write error.
    pub fn record(&mut self, direction: Direction, bytes: &[u8]) {
        let Some(out) = self.out.as_mut() else {
            return;
        };
        let mut line = String::with_capacity(bytes.len() * 2 + 4);
        line.push_str(match direction {
            Direction::FromSource => "<- ",
            Direction::ToSource => "-> ",
        });
        escape(bytes, &mut line);
        line.push('\n');

        let len = u64::try_from(line.len()).unwrap_or(u64::MAX);
        if self.written.saturating_add(len) > CAP - MARKER_LEN {
            // The marker always fits: `written` stays within `CAP - marker`.
            let _ = out.write_all(MARKER.as_bytes());
            self.out = None;
            return;
        }
        match out.write_all(line.as_bytes()) {
            Ok(()) => self.written += len,
            Err(err) => {
                tracing::warn!(error = %err, "transcript write failed; transcript stopped");
                self.out = None;
            }
        }
    }
}

/// Writes `bytes` as text: printable ASCII as itself, a backslash as `\\`, the
/// usual control escapes, and every other byte as `\xHH`. One line stays one
/// line, and no byte is lost.
pub fn escape(bytes: &[u8], out: &mut String) {
    for &byte in bytes {
        match byte {
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            b'\\' => out.push_str("\\\\"),
            0x20..=0x7e => out.push(char::from(byte)),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A writer whose contents the test can read after the transcript wrote.
    #[derive(Clone, Default)]
    struct Shared(Rc<RefCell<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Fails every write and counts the attempts.
    #[derive(Clone, Default)]
    struct Broken(Rc<RefCell<u32>>);

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            *self.0.borrow_mut() += 1;
            Err(std::io::Error::other("disk full"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn text(s: &Shared) -> String {
        String::from_utf8(s.0.borrow().clone()).unwrap()
    }

    #[test]
    fn escapes_controls_backslashes_and_non_ascii() {
        let mut out = String::new();
        escape(b"A\r\n\t\\ \x00\x7f\xff~", &mut out);
        assert_eq!(out, "A\\r\\n\\t\\\\ \\x00\\x7f\\xff~");
    }

    #[test]
    fn an_rtsp_request_is_one_line_with_its_crlfs_visible() {
        let mut out = String::new();
        escape(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n", &mut out);
        assert_eq!(out, "OPTIONS * RTSP/1.0\\r\\nCSeq: 1\\r\\n\\r\\n");
        assert!(!out.contains('\n'));
    }

    #[test]
    fn lines_are_marked_by_direction() {
        let shared = Shared::default();
        let mut t = Transcript::new(Box::new(shared.clone()), 0);
        t.record(Direction::FromSource, b"M1\r\n");
        t.record(Direction::ToSource, b"\x01");
        assert_eq!(text(&shared), "<- M1\\r\\n\n-> \\x01\n");
    }

    #[test]
    fn stops_at_the_cap_with_a_marker_and_never_goes_over() {
        let shared = Shared::default();
        let mut t = Transcript::new(Box::new(shared.clone()), 0);
        let chunk = vec![b'x'; 1000];
        for _ in 0..2_000 {
            t.record(Direction::FromSource, &chunk);
        }
        let got = shared.0.borrow().clone();
        assert!(
            got.len() as u64 <= CAP,
            "file grew past the cap: {}",
            got.len()
        );
        assert!(text(&shared).ends_with(MARKER));
        // Once stopped, nothing more is written.
        let before = got.len();
        t.record(Direction::ToSource, b"late");
        assert_eq!(shared.0.borrow().len(), before);
    }

    #[test]
    fn a_file_already_at_the_cap_records_nothing() {
        let shared = Shared::default();
        let mut t = Transcript::new(Box::new(shared.clone()), CAP);
        t.record(Direction::FromSource, b"hello");
        assert!(shared.0.borrow().is_empty());
    }

    #[test]
    fn existing_bytes_count_toward_the_cap() {
        let shared = Shared::default();
        let mut t = Transcript::new(Box::new(shared.clone()), CAP - MARKER_LEN - 4);
        t.record(Direction::FromSource, b"too long for what is left");
        assert_eq!(text(&shared), MARKER);
    }

    #[test]
    fn a_write_error_turns_the_transcript_off_and_is_not_retried() {
        let broken = Broken::default();
        let mut t = Transcript::new(Box::new(broken.clone()), 0);
        t.record(Direction::FromSource, b"one");
        t.record(Direction::ToSource, b"two");
        t.record(Direction::FromSource, b"three");
        assert_eq!(*broken.0.borrow(), 1, "one attempt, then off");
    }

    #[test]
    fn off_records_nothing_and_does_not_panic() {
        let mut t = Transcript::off();
        t.record(Direction::FromSource, b"anything");
    }
}
