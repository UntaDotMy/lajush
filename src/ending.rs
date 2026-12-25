//! The end of this process. On Windows it does without `ExitProcess`, which stops the other threads wherever they are and has the system's libraries tidy up behind them. With one stopped in the middle of the heap's work that went round in the heap for ever: about one `lajush run` in 10,000 in one process gave its answer and did not end.

/// So long the end waits at most for threads that still close files: the system closes them one by one, which takes longer than they do together.
#[cfg(windows)]
const SETTLING: std::time::Duration = std::time::Duration::from_millis(50);

/// Ends this process, with what is left in the buffer of its standard output written. @param status: its status.
pub fn end(status: i32) -> ! {
    #[cfg(windows)]
    {
        let _ = std::io::Write::flush(&mut std::io::stdout());
    }
    end_now(status)
}

/// Ends this process whatever its other threads do, one that writes to its standard output included. @param status: its status.
pub fn end_now(status: i32) -> ! {
    #[cfg(windows)]
    {
        crate::helpers::settle(SETTLING);
        crate::job::terminate_self(status);
    }
    std::process::exit(status)
}
