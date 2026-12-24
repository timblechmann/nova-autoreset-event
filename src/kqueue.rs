use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;
use std::time::{Duration, Instant};

/// An autoreset event.
///
/// See the [module-level documentation](..) for more information.
#[derive(Debug)]
pub struct AutoResetEvent {
    kq: OwnedFd,
    fds: [OwnedFd; 2],
}

enum KeventOutcome {
    Ready,
    Timeout,
    Interrupted,
}

/// Longest single kevent sleep; larger timeouts are rejected with EINVAL.
const MAX_KEVENT_TIMEOUT: Duration = Duration::from_secs(86_400);

// SAFETY: fd is a valid file descriptor owned by the caller.
unsafe fn set_nonblock_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: fd is valid for the duration of the call.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is valid; flags are a valid F_SETFL argument.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is valid; FD_CLOEXEC is a valid F_SETFD argument.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl AutoResetEvent {
    /// Creates a new autoreset event.
    pub fn new() -> io::Result<Self> {
        // SAFETY: kqueue() creates a new kernel queue or returns -1.
        let kq_raw = unsafe { libc::kqueue() };
        if kq_raw == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: kq_raw is a newly created kqueue fd owned by us.
        let kq = unsafe { OwnedFd::from_raw_fd(kq_raw) };

        let mut fds_raw = [0; 2];
        // SAFETY: fds_raw is a valid 2-element array.
        if unsafe { libc::pipe(fds_raw.as_mut_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fds_raw contains two newly created pipe fds owned by us.
        let fds = unsafe {
            [
                OwnedFd::from_raw_fd(fds_raw[0]),
                OwnedFd::from_raw_fd(fds_raw[1]),
            ]
        };
        for fd in &fds {
            // SAFETY: fd is valid and owned by us.
            unsafe { set_nonblock_cloexec(fd.as_raw_fd()) }?;
        }

        let event = Self { kq, fds };

        let mut ke: libc::kevent = unsafe { std::mem::zeroed() };
        ke.ident = event.fds[0].as_raw_fd() as libc::uintptr_t;
        ke.filter = libc::EVFILT_READ as libc::c_short;
        ke.flags = libc::EV_ADD as libc::c_ushort;

        // SAFETY: ke is fully initialized; the kqueue and pipe fds are ours.
        let res = unsafe {
            libc::kevent(
                event.kq.as_raw_fd(),
                &ke,
                1,
                ptr::null_mut(),
                0,
                ptr::null(),
            )
        };
        if res == -1 {
            return Err(io::Error::last_os_error());
        }

        Ok(event)
    }

    fn kevent_wait(&self, timeout: Option<Duration>) -> KeventOutcome {
        let mut ke: libc::kevent = unsafe { std::mem::zeroed() };

        let ts = timeout.map(|timeout| {
            let timeout = timeout.min(MAX_KEVENT_TIMEOUT);
            libc::timespec {
                tv_sec: timeout.as_secs() as libc::time_t,
                tv_nsec: timeout.subsec_nanos() as libc::c_long,
            }
        });
        let ts_ptr = match &ts {
            Some(ts) => ptr::addr_of!(*ts),
            None => ptr::null(),
        };

        // SAFETY: ke is a valid output buffer; timeout remains valid for the call.
        let res = unsafe { libc::kevent(self.kq.as_raw_fd(), ptr::null(), 0, &mut ke, 1, ts_ptr) };

        match res {
            -1 => {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    KeventOutcome::Interrupted
                } else {
                    panic!("kevent failed with error {err}");
                }
            }
            0 => KeventOutcome::Timeout,
            _ => {
                if ke.flags & libc::EV_ERROR as libc::c_ushort != 0 {
                    panic!(
                        "kevent failed with error {}",
                        io::Error::from_raw_os_error(ke.data as libc::c_int)
                    );
                }
                KeventOutcome::Ready
            }
        }
    }

    /// Drains the pipe and returns `true` if a signal was consumed.
    ///
    /// The drain is bounded so that concurrent signallers cannot keep the caller here.
    fn consume(&self) -> bool {
        let mut buf = [0u8; 1024];
        let mut consumed = false;
        // 64 reads cover a full 64 KiB pipe.
        let mut reads = 0;
        while reads < 64 {
            // SAFETY: buf is a valid buffer; fd is ours.
            let ret = unsafe {
                libc::read(
                    self.fds[0].as_raw_fd(),
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if ret >= 0 {
                consumed |= ret > 0;
                // A short read means the pipe is empty.
                if (ret as usize) < buf.len() {
                    break;
                }
                reads += 1;
                continue;
            }
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => break,
                _ => panic!("read failed with error {err}"),
            }
        }
        consumed
    }

    /// Waits for the event to be signalled.
    ///
    /// If the event is already in the signalled state, this function will return immediately and
    /// reset the event to the unsignalled state. Otherwise, it will block until another thread
    /// signals the event.
    pub fn wait(&self) {
        loop {
            match self.kevent_wait(None) {
                KeventOutcome::Ready => {
                    if self.consume() {
                        return;
                    }
                    // Another thread consumed the signal; keep waiting.
                }
                KeventOutcome::Timeout | KeventOutcome::Interrupted => continue,
            }
        }
    }

    /// Tries to wait for the event to be signalled.
    ///
    /// If the event is already in the signalled state, this function will return `true` immediately
    /// and reset the event to the unsignalled state. Otherwise, it will return `false` immediately.
    pub fn try_wait(&self) -> bool {
        self.try_wait_for(Duration::ZERO)
    }

    /// Tries to wait for the event to be signalled for a specified duration.
    ///
    /// If the event is already in the signalled state, this function will return `true` immediately
    /// and reset the event to the unsignalled state. If the event is signalled within the timeout,
    /// it will return `true`. Otherwise, it will return `false`.
    pub fn try_wait_for(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        let mut first = true;
        loop {
            let remaining = if first {
                first = false;
                Some(timeout)
            } else {
                timeout
                    .checked_sub(start.elapsed())
                    .filter(|r| !r.is_zero())
            };
            let Some(remaining) = remaining else {
                return false;
            };

            match self.kevent_wait(Some(remaining)) {
                KeventOutcome::Ready => {
                    if self.consume() {
                        return true;
                    }
                    // Another thread consumed the signal; retry until deadline.
                }
                KeventOutcome::Timeout => {
                    if remaining <= MAX_KEVENT_TIMEOUT {
                        return false;
                    }
                }
                KeventOutcome::Interrupted => continue,
            }
        }
    }

    /// Signals the event.
    ///
    /// If there is a thread waiting on the event, it will be woken up and the event will be reset
    /// to the unsignalled state. If there are no threads waiting, the event will remain in the
    /// signalled state until a thread waits on it.
    pub fn signal(&self) {
        let buf = [0u8; 1];
        loop {
            // SAFETY: buf is a valid 1-byte buffer; fd is ours.
            let ret = unsafe {
                libc::write(
                    self.fds[1].as_raw_fd(),
                    buf.as_ptr() as *const libc::c_void,
                    1,
                )
            };
            if ret >= 0 {
                return;
            }
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::Interrupted => continue,
                // Pipe full means a signal is already pending; it coalesces.
                io::ErrorKind::WouldBlock => return,
                _ => panic!("write failed with error {err}"),
            }
        }
    }
}

impl AsRawFd for AutoResetEvent {
    fn as_raw_fd(&self) -> RawFd {
        self.fds[0].as_raw_fd()
    }
}

impl AsFd for AutoResetEvent {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fds[0].as_fd()
    }
}

#[cfg(feature = "tokio")]
impl AutoResetEvent {
    /// Creates an [`AutoResetEventAsyncListener`](crate::AutoResetEventAsyncListener) that can
    /// asynchronously wait for this event within a tokio runtime.
    ///
    /// The listener polls the pipe read-end, which is written to by [`signal`](Self::signal).
    ///
    /// # Panics
    ///
    /// Panics if called outside a tokio runtime with IO enabled.
    #[cfg_attr(docsrs, doc(cfg(feature = "tokio")))]
    pub fn async_listener(&self) -> io::Result<crate::AutoResetEventAsyncListener<'_>> {
        crate::AutoResetEventAsyncListener::new(self)
    }
}
