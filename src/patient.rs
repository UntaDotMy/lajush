//! The output of a command whose reader may leave before all is written, as `head` does.

use std::io::{self, Write};

use brush_core::Shell;
use brush_core::extensions::ShellExtensions;
use brush_core::openfiles::OpenFile;

/// So much do GNU's programs put together before they write it into a pipe.
pub(crate) const BLOCK: u64 = 4096;

/// An output that goes on taking what is written once nobody reads it any more, for as long as the program that the command stands for would not know: that writes whole blocks, and is ended by the first that nobody takes.
/// Until then it reads all of its input, for whoever writes that may have more to do: `make | grep error | head -n 1` makes everything.
pub(crate) struct Patient<W> {
    out: W,
    /// The size of the program's blocks; nothing where the command ends with the first write that nobody takes.
    block: Option<u64>,
    /// So much was written.
    written: u64,
    /// The end of the last block that the reader took part of, once it has left.
    left: Option<u64>,
}

impl<W: Write> Patient<W> {
    /// @param out: where to write. @param block: the size of the program's blocks; nothing where the command ends with the first write that nobody takes.
    pub(crate) const fn new(out: W, block: Option<u64>) -> Self {
        Self { out, block, written: 0, left: None }
    }

    /// Whether the command goes on when its reader has left.
    pub(crate) const fn is_patient(&self) -> bool {
        self.block.is_some()
    }

    /// Says that all is written, and fails where the program's last block would have found no reader.
    pub(crate) fn end(&mut self) -> io::Result<()> {
        self.out.flush()?;
        if self.left.is_some_and(|left| self.written > left) { Err(io::ErrorKind::BrokenPipe.into()) } else { Ok(()) }
    }
}

impl<W: Write> Write for Patient<W> {
    /// @param bytes: what is written.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.left.is_none() {
            match (self.out.write(bytes), self.block) {
                (Err(e), Some(block)) if e.kind() == io::ErrorKind::BrokenPipe => self.left = Some(self.written.next_multiple_of(block)),
                (written, _) => {
                    self.written += written.as_ref().map_or(0, |count| *count as u64);
                    return written;
                }
            }
        }
        self.written += bytes.len() as u64;
        let is_known = self.left.zip(self.block).is_some_and(|(left, block)| self.written >= left + block);
        if is_known { Err(io::ErrorKind::BrokenPipe.into()) } else { Ok(bytes.len()) }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.left.is_some() { Ok(()) } else { self.out.flush() }
    }
}

/// Whether somebody may ask how a command ended that is no pipeline's last: with `pipefail`, or where a text that the shell runs names `PIPESTATUS`. @param shell: the shell.
pub(crate) fn is_status_asked<SE: ShellExtensions>(shell: &Shell<SE>) -> bool {
    shell.options().return_last_failure_from_pipeline || shell.may_ask_statuses()
}

/// Whether an output is a pipe whose reader has left, asked without writing to it. @param output: the output.
pub(crate) fn is_left(output: &OpenFile) -> bool {
    #[cfg(unix)]
    use std::os::fd::AsRawFd as _;
    #[cfg(windows)]
    use std::os::windows::io::AsRawHandle as _;
    let raw = match output {
        #[cfg(unix)]
        OpenFile::PipeWriter(pipe) => pipe.as_raw_fd(),
        #[cfg(unix)]
        OpenFile::Stdout(stdout) => stdout.as_raw_fd(),
        #[cfg(unix)]
        OpenFile::Stderr(stderr) => stderr.as_raw_fd(),
        #[cfg(windows)]
        OpenFile::PipeWriter(pipe) => pipe.as_raw_handle(),
        #[cfg(windows)]
        OpenFile::Stdout(stdout) => stdout.as_raw_handle(),
        #[cfg(windows)]
        OpenFile::Stderr(stderr) => stderr.as_raw_handle(),
        _ => return false,
    };
    crate::job::pipe_reader_gone(raw)
}

/// Whether nobody reads any more what this process writes. What the commands of a batch write is only kept until all of them are over; bash's own would end with their next write then, and so do these.
pub(crate) fn is_unread() -> bool {
    is_left(&std::io::stdout().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes so many bytes, and has no reader then.
    struct Short(usize);

    impl Write for Short {
        /// @param bytes: what is written.
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.0 == 0 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let count = self.0.min(bytes.len());
            self.0 -= count;
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Each case: what the reader takes, what is written in all, whether each write goes well, and whether the end does.
    #[test]
    fn a_program_learns_by_whole_blocks_that_its_reader_left() {
        let cases = [
            (10, 100, true, true),
            (10, 4096, true, true),
            (10, 4097, true, false),
            (10, 8191, true, false),
            (10, 8192, false, false),
            (4096, 4096, true, true),
            (4096, 4097, true, false),
            (4097, 8192, true, true),
            (4097, 12_288, false, false),
            (0, 1, true, false),
            (0, 4096, false, false),
            (100_000, 90_000, true, true),
        ];
        for (taken, all, goes_on, ends_well) in cases {
            let mut out = Patient::new(Short(taken), Some(BLOCK));
            let is_written = (0..all).all(|_| out.write_all(b"x").is_ok());
            assert_eq!((is_written, out.end().is_ok()), (goes_on, ends_well), "{taken} of {all}");
        }
        let mut out = Patient::new(Short(1), None);
        assert!(out.write_all(b"x").is_ok() && out.write_all(b"x").is_err());
        assert!(!out.is_patient() && out.end().is_ok());
    }
}
