//! A short wait for another thread. Windows ends every other wait that has a limit on the tick of its clock, up to 15.6 ms late.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
    WaitForMultipleObjects,
};

/// One thread waits for another to ring, for less than a millisecond if it must.
pub(crate) struct Moment {
    bell: OwnedHandle,
    timer: OwnedHandle,
}

/// Takes over a new handle. @param handle: what the system gave.
fn owned(handle: RawHandle) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

impl Moment {
    /// @returns an error where the system has no timer this fine: before Windows 10 1803.
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: no attributes and no names; what it returns is looked at.
        let bell = owned(unsafe { CreateEventW(null(), 0, 0, null()) })?;
        // SAFETY: as above.
        let timer = owned(unsafe { CreateWaitableTimerExW(null(), null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) })?;
        Ok(Self { bell, timer })
    }

    /// Ends the wait of the other thread, or its next one.
    pub(crate) fn ring(&self) {
        // SAFETY: an open event.
        unsafe { SetEvent(self.bell.as_raw_handle()) };
    }

    /// Waits for a ring. @param time: how long at most. @returns whether there was one.
    pub(crate) fn wait(&self, time: Duration) -> bool {
        let due = -i64::try_from(time.as_nanos() / 100).unwrap_or(i64::MAX).max(1);
        // SAFETY: an open timer, and a valid time to start from now.
        let is_set = unsafe { SetWaitableTimer(self.timer.as_raw_handle(), &raw const due, 0, None, null_mut(), 0) } != 0;
        let both = [self.bell.as_raw_handle(), self.timer.as_raw_handle()];
        // SAFETY: two open handles; without a timer it only looks.
        (unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, if is_set { INFINITE } else { 0 }) }) == WAIT_OBJECT_0
    }
}

#[cfg(test)]
mod tests {
    use super::Moment;
    use std::time::{Duration, Instant};

    #[test]
    fn a_wait_ends_with_the_ring_or_soon_after_its_time() {
        let moment = Moment::new().unwrap();
        moment.ring();
        assert!(moment.wait(Duration::from_secs(60)), "rung before the wait");
        let start = Instant::now();
        let quickest = (0..20).map(|_| {
            let start = Instant::now();
            assert!(!moment.wait(Duration::from_micros(300)));
            start.elapsed()
        });
        let quickest = quickest.min().unwrap();
        assert!(quickest >= Duration::from_micros(250) && quickest < Duration::from_millis(5), "{quickest:?} of {:?}", start.elapsed());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(20));
                moment.ring();
            });
            assert!(moment.wait(Duration::from_secs(60)));
        });
    }
}
