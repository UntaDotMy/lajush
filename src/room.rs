//! Room in the system's table of the files that this process has open. Linux doubles that table when it is full, and has a process with several threads wait for all processors before it takes the new one: 10 to 30 ms each time, at 64, 128, 256 files and so on. With one thread there is no such wait, and the table never gets smaller.

/// For so many files there is room from the start: a shell has one or two open for each of its jobs. It takes the system some 3 µs.
const FILES: libc::rlim_t = 4096;

/// Makes the room. The calling thread is to be the only one of the process, as it would have to wait too otherwise.
pub(crate) fn make() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: a place of its own.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        return;
    }
    let last = libc::c_int::try_from(limit.rlim_cur.min(FILES)).unwrap_or(0) - 1;
    for file in 0..3 {
        // SAFETY: the system takes any numbers here, and what it opens is closed here again.
        unsafe {
            let far = libc::fcntl(file, libc::F_DUPFD_CLOEXEC, last.max(0));
            if far >= 0 {
                libc::close(far);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many files the table of a process has room for now. @param process: its number.
    fn room(process: libc::pid_t) -> u64 {
        let status = std::fs::read_to_string(format!("/proc/{process}/status")).unwrap();
        let size = status.lines().find_map(|line| line.strip_prefix("FDSize:")).unwrap();
        size.trim().parse().unwrap()
    }

    #[test]
    fn a_process_has_room_for_many_files_at_once() {
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: a place of its own.
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) };
        // SAFETY: the copy has one thread, asks the system alone and waits for its end.
        let copy = unsafe { libc::fork() };
        if copy == 0 {
            make();
            loop {
                // SAFETY: it takes nothing.
                unsafe { libc::pause() };
            }
        }
        let wanted = limit.rlim_cur.min(FILES);
        let begun = std::time::Instant::now();
        while room(copy) < wanted && begun.elapsed() < std::time::Duration::from_secs(20) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let got = room(copy);
        // SAFETY: the copy is this test's.
        unsafe {
            libc::kill(copy, libc::SIGKILL);
            libc::waitpid(copy, std::ptr::null_mut(), 0);
        }
        assert!(got >= wanted, "{got} of {wanted}");
    }
}
