//! Lines of a container's log, in bounded memory.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures::{AsyncBufRead, Stream};

/// Longest piece of a line held at once. The container picks the length of
/// its lines, and may never end one.
const MAX_LINE: usize = 16 * 1024;

/// Yields lines without their ending. A line over [`MAX_LINE`] is yielded in
/// pieces, cut between characters.
pub(crate) struct LogLines<R> {
    reader: R,
    line: Vec<u8>,
}

impl<R> LogLines<R> {
    pub(crate) fn new(reader: R) -> Self {
        Self {
            reader,
            line: Vec::new(),
        }
    }

    fn take_line(&mut self) -> io::Result<String> {
        let mut line = std::mem::take(&mut self.line);
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        String::from_utf8(line).map_err(not_utf8)
    }

    /// The line so far. A character cut at its end stays for the next piece.
    fn take_piece(&mut self) -> io::Result<String> {
        let mut piece = std::mem::take(&mut self.line);
        if let Err(error) = std::str::from_utf8(&piece)
            && error.error_len().is_none()
        {
            self.line = piece.split_off(error.valid_up_to());
        }
        String::from_utf8(piece).map_err(not_utf8)
    }
}

fn not_utf8(_: std::string::FromUtf8Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "log is not valid UTF-8")
}

impl<R: AsyncBufRead + Unpin> Stream for LogLines<R> {
    type Item = io::Result<String>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            let available = match ready!(Pin::new(&mut this.reader).poll_fill_buf(cx)) {
                Ok(available) => available,
                Err(error) => return Poll::Ready(Some(Err(error))),
            };
            if available.is_empty() {
                return Poll::Ready(if this.line.is_empty() {
                    None
                } else {
                    Some(String::from_utf8(std::mem::take(&mut this.line)).map_err(not_utf8))
                });
            }
            let room = MAX_LINE - this.line.len();
            // One byte past the room, so that a line of exactly the maximum
            // is still seen to end.
            let window = &available[..available.len().min(room + 1)];
            if let Some(end) = window.iter().position(|byte| *byte == b'\n') {
                this.line.extend_from_slice(&window[..end]);
                Pin::new(&mut this.reader).consume(end + 1);
                return Poll::Ready(Some(this.take_line()));
            }
            if room == 0 {
                return Poll::Ready(Some(this.take_piece()));
            }
            let taken = window.len().min(room);
            this.line.extend_from_slice(&window[..taken]);
            Pin::new(&mut this.reader).consume(taken);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{StreamExt as _, TryStreamExt as _, io::BufReader};

    async fn lines(log: &[u8]) -> io::Result<Vec<String>> {
        // A small odd buffer, so that lines and characters span reads.
        LogLines::new(BufReader::with_capacity(7, log))
            .try_collect()
            .await
    }

    #[tokio::test]
    async fn ordinary_lines_are_unchanged() {
        assert_eq!(
            lines(b"one\r\n\ntwo\nlast").await.unwrap(),
            ["one", "", "two", "last"]
        );
        assert!(lines(b"").await.unwrap().is_empty());
        let longest = "a".repeat(MAX_LINE);
        assert_eq!(
            lines(format!("{longest}\nb\n").as_bytes()).await.unwrap(),
            [longest.as_str(), "b"]
        );
    }

    #[tokio::test]
    async fn a_long_line_is_cut_between_characters_and_loses_nothing() {
        let long = format!("a{}", "\u{20ac}".repeat(MAX_LINE));
        let pieces = lines(format!("{long}\nnext\n").as_bytes()).await.unwrap();
        assert!(pieces.iter().all(|piece| piece.len() <= MAX_LINE));
        let (next, pieces) = pieces.split_last().unwrap();
        assert_eq!(next, "next");
        assert_eq!(pieces.concat(), long);
    }

    #[tokio::test]
    async fn bytes_that_are_not_utf8_are_an_error() {
        let mut lines = LogLines::new(&b"\xff\nnext\n"[..]);
        assert_eq!(
            lines.next().await.unwrap().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(lines.next().await.unwrap().unwrap(), "next");
    }
}
