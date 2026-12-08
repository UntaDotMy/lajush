//! Length-prefixed frames: the byte protocol between the MCP server and its
//! workers.
//!
//! A frame is a 4-byte little-endian length followed by that many bytes; the
//! bytes are opaque here. I/O is blocking. A stream must have one writer at a
//! time: each call writes its frame in one piece, but two threads sharing a
//! writer must still go through a single owner. A read that fails part-way
//! leaves the stream out of step, so its peer must be retired.

use std::io::{self, ErrorKind, Read, Write};

/// Writes `payload` as one frame and flushes. A payload longer than
/// `max_len` is refused with `InvalidInput` and nothing is written.
pub fn write_frame(w: &mut impl Write, payload: &[u8], max_len: u32) -> io::Result<()> {
    let len = u32::try_from(payload.len()).ok().filter(|&n| n <= max_len).ok_or_else(|| {
        io::Error::new(
            ErrorKind::InvalidInput,
            format!("frame of {} bytes is over the {max_len}-byte limit", payload.len()),
        )
    })?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(payload);
    w.write_all(&frame)?;
    w.flush()
}

/// Reads one frame of at most `max_len` bytes.
///
/// Returns `Ok(None)` when the stream ends cleanly between frames. A stream
/// that ends inside a header or a body is `UnexpectedEof`; a length over
/// `max_len` is `InvalidData`, refused before anything is allocated.
pub fn read_frame(r: &mut impl Read, max_len: u32) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < header.len() {
        match r.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => {
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    format!("stream ended inside a frame header ({got} of 4 bytes)"),
                ));
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_le_bytes(header);
    if len > max_len {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("frame of {len} bytes is over the {max_len}-byte limit"),
        ));
    }
    let mut body = vec![0; len as usize];
    r.read_exact(&mut body).map_err(|e| match e.kind() {
        ErrorKind::UnexpectedEof => io::Error::new(ErrorKind::UnexpectedEof, "stream ended inside a frame body"),
        _ => e,
    })?;
    Ok(Some(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that hands out one byte per call.
    struct OneByte<'a>(&'a [u8]);

    impl Read for OneByte<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match (self.0.split_first(), buf.first_mut()) {
                (Some((b, rest)), Some(slot)) => {
                    *slot = *b;
                    self.0 = rest;
                    Ok(1)
                }
                _ => Ok(0),
            }
        }
    }

    /// A writer that counts its `write` calls.
    #[derive(Default)]
    struct CountingWriter {
        bytes: Vec<u8>,
        writes: usize,
    }

    impl Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_frame_goes_out_in_one_write() {
        let mut w = CountingWriter::default();
        write_frame(&mut w, b"payload", 64).unwrap();
        assert_eq!((w.writes, w.bytes.len()), (1, 4 + 7));
    }

    fn encode(payloads: &[&[u8]], max: u32) -> Vec<u8> {
        let mut out = Vec::new();
        for p in payloads {
            write_frame(&mut out, p, max).unwrap();
        }
        out
    }

    #[test]
    fn round_trip_empty_and_back_to_back() {
        let bytes = encode(&[b"hello", b"", b"\0\xff\xfe"], 1024);
        let mut r = bytes.as_slice();
        assert_eq!(read_frame(&mut r, 1024).unwrap(), Some(b"hello".to_vec()));
        assert_eq!(read_frame(&mut r, 1024).unwrap(), Some(Vec::new()));
        assert_eq!(read_frame(&mut r, 1024).unwrap(), Some(b"\0\xff\xfe".to_vec()));
        assert_eq!(read_frame(&mut r, 1024).unwrap(), None);
    }

    #[test]
    fn one_byte_at_a_time() {
        let bytes = encode(&[b"abc", b"defg"], 16);
        let mut r = OneByte(&bytes);
        assert_eq!(read_frame(&mut r, 16).unwrap(), Some(b"abc".to_vec()));
        assert_eq!(read_frame(&mut r, 16).unwrap(), Some(b"defg".to_vec()));
        assert_eq!(read_frame(&mut r, 16).unwrap(), None);
    }

    #[test]
    fn a_cut_header_is_not_a_clean_end() {
        let bytes = encode(&[b"abc"], 16);
        for cut in 1..4 {
            let err = read_frame(&mut &bytes[..cut], 16).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::UnexpectedEof, "cut at {cut}");
        }
    }

    #[test]
    fn a_cut_body_is_not_a_clean_end() {
        let bytes = encode(&[b"abcdef"], 16);
        let err = read_frame(&mut &bytes[..7], 16).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
    }

    #[test]
    fn the_limit_is_inclusive_and_checked_before_allocating() {
        for max in [4u32, 64] {
            let exact = vec![7u8; max as usize];
            let bytes = encode(&[&exact], max);
            assert_eq!(read_frame(&mut bytes.as_slice(), max).unwrap(), Some(exact.clone()));
            let over = vec![7u8; max as usize + 1];
            let mut sink = Vec::new();
            assert_eq!(write_frame(&mut sink, &over, max).unwrap_err().kind(), ErrorKind::InvalidInput);
            assert!(sink.is_empty(), "nothing written for a refused frame");
            let bytes = encode(&[&over], max + 1);
            assert_eq!(read_frame(&mut bytes.as_slice(), max).unwrap_err().kind(), ErrorKind::InvalidData);
        }
        // A huge length with no body behind it is refused, not allocated.
        let header = u32::MAX.to_le_bytes();
        assert_eq!(read_frame(&mut header.as_slice(), 1024).unwrap_err().kind(), ErrorKind::InvalidData);
    }
}
