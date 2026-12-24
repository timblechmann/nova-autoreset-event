use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

/// An autoreset event.
///
/// See the [module-level documentation](..) for more information.
#[derive(Debug)]
pub struct AutoResetEvent {
    fds: [OwnedFd; 2],
}

enum PollOutcome {
    Ready,
    Timeout,
    Interrupted,
}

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
        let mut fds_raw = [0; 2];
        // SAFETY: fds_raw is a valid 2-element array.
        let res = unsafe { libc::pipe(fds_raw.as_mut_ptr()) };

        if res == -1 {
            Err(io::Error::last_os_error())
        } else {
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
            Ok(Self { fds })
        }
    }

    fn poll_readable(&self, millis: libc::c_int) -> PollOutcome {
        let mut pollfd = libc::pollfd {
            fd: self.fds[0].as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };

        // SAFETY: pollfd points to a valid, initialized pollfd for this fd.
        let ret = unsafe { libc::poll(&mut pollfd, 1, millis) };

        match ret {
            -1 => {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    PollOutcome::Interrupted
                } else {
                    panic!("poll failed with error {err}");
                }
            }
            0 => PollOutcome::Timeout,
            _ => {
                if pollfd.revents & libc::POLLIN != 0 {
                    PollOutcome::Ready
                } else {
                    PollOutcome::Timeout
                }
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
            match self.poll_readable(-1) {
                PollOutcome::Ready => {
                    if self.consume() {
                        return;
                    }
                    // Another thread consumed the signal; keep waiting.
                }
                PollOutcome::Timeout | PollOutcome::Interrupted => continue,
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
            let millis = if first {
                first = false;
                timeout
                    .as_nanos()
                    .div_ceil(1_000_000)
                    .min(libc::c_int::MAX as u128) as libc::c_int
            } else {
                match timeout.checked_sub(start.elapsed()) {
                    Some(remaining) if !remaining.is_zero() => remaining
                        .as_nanos()
                        .div_ceil(1_000_000)
                        .min(libc::c_int::MAX as u128)
                        as libc::c_int,
                    _ => return false,
                }
            };

            match self.poll_readable(millis) {
                PollOutcome::Ready => {
                    if self.consume() {
                        return true;
                    }
                    // Another thread consumed the signal; retry until deadline.
                }
                PollOutcome::Timeout => {
                    if millis == 0 || timeout.checked_sub(start.elapsed()).is_none() {
                        return false;
                    }
                }
                PollOutcome::Interrupted => continue,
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
    /// # Panics
    ///
    /// Panics if called outside a tokio runtime with IO enabled.
    #[cfg_attr(docsrs, doc(cfg(feature = "tokio")))]
    pub fn async_listener(&self) -> io::Result<crate::AutoResetEventAsyncListener<'_>> {
        crate::AutoResetEventAsyncListener::new(self)
    }
}
