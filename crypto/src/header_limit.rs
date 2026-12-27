//! A limit on the age header.
//!
//! age reads a header into memory without a limit and parses it again from
//! the start after every line, so a forged one that never ends costs memory
//! for its whole size and time for the square of it.

use std::io::{self, BufRead, BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Most bytes a file's header, with the payload nonce, may have. A file to
/// one recipient needs about 2 KB, so this has room for several.
pub const MAX_HEADER_LEN: usize = 16 * 1024;
/// Most lines it may have: each one costs another parse of all before it.
const MAX_HEADER_LINES: usize = 256;

/// Buffers `R`, and fails once the header limits are passed, until
/// [`HeaderLimit::lift`].
pub(crate) struct HeaderLimited<R> {
    inner: BufReader<R>,
    lifted: Arc<AtomicBool>,
    bytes_left: usize,
    lines_left: usize,
}

/// Lifts the limit of a reader that age has taken ownership of.
pub(crate) struct HeaderLimit(Arc<AtomicBool>);

impl HeaderLimit {
    pub(crate) fn lift(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl<R: Read> HeaderLimited<R> {
    pub(crate) fn new(input: R) -> (Self, HeaderLimit) {
        let lifted = Arc::new(AtomicBool::new(false));
        let reader = Self {
            inner: BufReader::new(input),
            lifted: lifted.clone(),
            bytes_left: MAX_HEADER_LEN,
            lines_left: MAX_HEADER_LINES,
        };
        (reader, HeaderLimit(lifted))
    }

    fn is_lifted(&self) -> bool {
        self.lifted.load(Ordering::Relaxed)
    }
}

impl<R: Read> BufRead for HeaderLimited<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.is_lifted() {
            return self.inner.fill_buf();
        }
        if self.bytes_left == 0 || self.lines_left == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "age header is too large",
            ));
        }
        let buffered = self.inner.fill_buf()?;
        Ok(&buffered[..buffered.len().min(self.bytes_left)])
    }

    fn consume(&mut self, amount: usize) {
        if !self.is_lifted() {
            let taken = self.inner.buffer().iter().take(amount);
            let lines = taken.filter(|byte| **byte == b'\n').count();
            self.lines_left = self.lines_left.saturating_sub(lines);
            self.bytes_left = self.bytes_left.saturating_sub(amount);
        }
        self.inner.consume(amount);
    }
}

impl<R: Read> Read for HeaderLimited<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.is_lifted() {
            return self.inner.read(buf);
        }
        let mut available = self.fill_buf()?;
        let read = available.read(buf)?;
        self.consume(read);
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CryptoError, DecryptReader, Identity, RecipientKind, open, seal};

    /// Repeats `line` after `start` without end, counting what is taken.
    struct Endless {
        start: &'static [u8],
        line: &'static [u8],
        taken: usize,
    }

    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            for byte in buf.iter_mut() {
                *byte = match self.start.get(self.taken) {
                    Some(byte) => *byte,
                    None => self.line[(self.taken - self.start.len()) % self.line.len()],
                };
                self.taken += 1;
            }
            Ok(buf.len())
        }
    }

    #[test]
    fn a_header_that_never_ends_is_refused_early() {
        let identity = Identity::generate(RecipientKind::MlKem768X25519);
        const FULL_LINE: &[u8] =
            b"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n";
        assert_eq!(FULL_LINE.len(), 65);
        let forged: [(&[u8], &[u8]); 4] = [
            // One stanza whose body goes on, no newline at all, many stanzas,
            // and an unknown version.
            (b"age-encryption.org/v1\n-> x\n", FULL_LINE),
            (b"age-encryption.org/v1\n-> ", b"A"),
            (b"age-encryption.org/v1\n", b"-> x\n"),
            (b"age-encryption.org/", b"v"),
        ];
        for (start, line) in forged {
            let mut input = Endless {
                start,
                line,
                taken: 0,
            };
            assert!(matches!(
                DecryptReader::new(&[&identity], &mut input),
                Err(CryptoError::Decrypt)
            ));
            assert!(input.taken <= 2 * MAX_HEADER_LEN, "read {}", input.taken);
        }
    }

    #[test]
    fn a_header_has_a_limited_number_of_lines() {
        let mut input = Endless {
            start: b"",
            line: b"\n",
            taken: 0,
        };
        let (mut reader, _limit) = HeaderLimited::new(&mut input);
        let mut line = Vec::new();
        for _ in 0..MAX_HEADER_LINES {
            assert_eq!(reader.read_until(b'\n', &mut line).unwrap(), 1);
        }
        assert!(reader.read_until(b'\n', &mut line).is_err());
    }

    #[test]
    fn the_payload_is_not_limited() {
        let identity = Identity::generate(RecipientKind::MlKem768X25519);
        for len in [0, MAX_HEADER_LEN, 1024 * 1024] {
            let plain = vec![b'\n'; len];
            let sealed = seal(&identity.recipient(), &plain).unwrap();
            assert_eq!(*open(&identity, &sealed).unwrap(), plain);
        }
    }
}
