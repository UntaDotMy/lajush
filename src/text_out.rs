//! Buffered output that takes the shell's text: see [`TextOut`].

use std::fmt;
use std::io::{self, BufWriter, Write};

use brush_core::rawbytes;

/// A buffered output. What is formatted into it (`write!`) is the shell's text, whose stand-ins for bytes that are not UTF-8 become those bytes again;
/// bytes written as such stay as they are.
pub(crate) struct TextOut<W: Write>(BufWriter<W>);

impl<W: Write> TextOut<W> {
    /// @param room: how many bytes it holds back at most. @param to: where they go.
    pub(crate) fn with_capacity(room: usize, to: W) -> Self {
        Self(BufWriter::with_capacity(room, to))
    }

    /// Where the bytes go; what is held back is not there yet.
    pub(crate) fn target(&mut self) -> &mut W {
        self.0.get_mut()
    }

    /// Lets go of what it holds, unwritten.
    pub(crate) fn discard(self) {
        drop(self.0.into_parts());
    }
}

/// Passes on at once what a buffered output is given: for input that may have to be waited for.
pub(crate) struct AtOnce<'a, W: Write>(pub(crate) &'a mut TextOut<W>);

impl<W: Write> Write for AtOnce<'_, W> {
    /// @param bytes: what is written, as it is.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.0.write(bytes)?;
        self.0.flush()?;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl<W: Write> Write for TextOut<W> {
    /// @param bytes: what is written, as it is.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    /// @param bytes: what is written, as it is.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.write_all(bytes)
    }

    /// @param text: the text to format.
    fn write_fmt(&mut self, text: fmt::Arguments<'_>) -> io::Result<()> {
        /// The buffer that formatted text goes to, and what writing to it failed with.
        struct Pieces<'a, W: Write>(&'a mut BufWriter<W>, io::Result<()>);

        impl<W: Write> fmt::Write for Pieces<'_, W> {
            /// @param piece: the next of the text.
            fn write_str(&mut self, piece: &str) -> fmt::Result {
                self.1 = self.0.write_all(&rawbytes::encode(piece));
                self.1.as_ref().map_or(Err(fmt::Error), |()| Ok(()))
            }
        }

        let mut pieces = Pieces(&mut self.0, Ok(()));
        let written = fmt::write(&mut pieces, text);
        pieces.1?;
        written.map_err(io::Error::other)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_text_leaves_as_the_bytes_it_stands_for() {
        let mut to = Vec::new();
        let mut out = TextOut::with_capacity(8, &mut to);
        let name = rawbytes::decode(b"caf\xe9 \xff");
        writeln!(out, "{name}: é").unwrap();
        out.write_all("\u{10feff}".as_bytes()).unwrap();
        out.flush().unwrap();
        drop(out);
        assert_eq!(to, ["caf".as_bytes(), b"\xe9 \xff: ", "é\n\u{10feff}".as_bytes()].concat());
    }
}
