//! Newline-delimited JSON-RPC 2.0 transport over a Unix stream socket, plus a
//! small client used by the CLI and tests.

pub mod client;

use serde::Serialize;
use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

/// Maximum size of one JSON-RPC message line (1 MiB), excluding the newline.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    #[error("message exceeds the maximum size of {max} bytes")]
    TooLarge { max: usize },
}

/// Read one newline-terminated line, refusing lines longer than `max` bytes.
///
/// Returns `Ok(None)` at EOF with no pending bytes. A final line without a
/// trailing newline is returned as-is. The trailing newline (and a preceding
/// `\r`) are stripped.
pub async fn read_line_limited<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max: usize,
) -> Result<Option<Vec<u8>>, FrameError> {
    let mut out = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if out.is_empty() {
                return Ok(None);
            }
            return Ok(Some(out));
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            out.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            if out.len() > max {
                return Err(FrameError::TooLarge { max });
            }
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(Some(out));
        }
        let len = available.len();
        out.extend_from_slice(available);
        reader.consume(len);
        if out.len() > max {
            return Err(FrameError::TooLarge { max });
        }
    }
}

/// Serialize `value` as one JSON line (newline-terminated) and flush.
pub async fn write_json_line<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> io::Result<()> {
    let mut bytes =
        serde_json::to_vec(value).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn reads_lines_and_strips_newlines() {
        let data = b"one\ntwo\r\nthree";
        let mut reader = BufReader::new(Cursor::new(&data[..]));
        assert_eq!(
            read_line_limited(&mut reader, 16).await.unwrap(),
            Some(b"one".to_vec())
        );
        assert_eq!(
            read_line_limited(&mut reader, 16).await.unwrap(),
            Some(b"two".to_vec())
        );
        assert_eq!(
            read_line_limited(&mut reader, 16).await.unwrap(),
            Some(b"three".to_vec())
        );
        assert_eq!(read_line_limited(&mut reader, 16).await.unwrap(), None);
    }

    #[tokio::test]
    async fn rejects_overlong_lines() {
        let data = b"0123456789\n";
        let mut reader = BufReader::new(Cursor::new(&data[..]));
        match read_line_limited(&mut reader, 4).await {
            Err(FrameError::TooLarge { max }) => assert_eq!(max, 4),
            other => panic!("unexpected: {other:?}"),
        }
        // exactly max bytes is allowed
        let data = b"abcd\n";
        let mut reader = BufReader::new(Cursor::new(&data[..]));
        assert_eq!(
            read_line_limited(&mut reader, 4).await.unwrap(),
            Some(b"abcd".to_vec())
        );
    }
}
