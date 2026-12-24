use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

/// An autoreset event.
///
/// See the [module-level documentation](..) for more information.
#[derive(Debug)]
pub struct AutoResetEvent {
    fd: OwnedFd,
}

enum PollOutcome {
    Ready,
    Timeout,
    Interrupted,
}

impl AutoResetEvent {
    /// Creates a new autoreset event.
    pub fn new() -> io::Result<Self> {
        // SAFETY: eventfd with a valid (zero) initial value and flags.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };

        if fd == -1 {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: fd is a newly created eventfd owned by us.
            Ok(Self {
                fd: unsafe { OwnedFd::from_raw_fd(fd) },
            })
        }
    }

    fn poll_readable(&self, millis: libc::c_int) -> PollOutcome {
        let mut pollfd = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };

        // SAFETY: pollfd points to valid, initialized pollfd for this fd.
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

    /// Attempts to consume the signal without blocking.
    ///
    /// Returns `false` if another thread consumed it first.
    fn consume(&self) -> bool {
        let mut value: u64 = 0;
        loop {
            // SAFETY: value is a valid 8-byte buffer; fd is ours.
            let ret = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    &mut value as *mut _ as *mut libc::c_void,
                    std::mem::size_of::<u64>(),
                )
            };
            if ret >= 0 {
                return true;
            }
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => return false,
                _ => panic!("read failed with error {err}"),
            }
        }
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
                PollOutcome::Timeout => continue,
                PollOutcome::Interrupted => continue,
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
                    // Stop once the deadline passed, or when the poll itself
                    // used a 0 ms timeout.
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
        let value: u64 = 1;
        loop {
            // SAFETY: value is a valid 8-byte buffer; fd is ours.
            let ret = unsafe {
                libc::write(
                    self.fd.as_raw_fd(),
                    &value as *const _ as *const libc::c_void,
                    std::mem::size_of::<u64>(),
                )
            };
            if ret >= 0 {
                return;
            }
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::Interrupted => continue,
                // Counter at maximum: event already pending, signal coalesces.
                io::ErrorKind::WouldBlock => return,
                _ => panic!("write failed with error {err}"),
            }
        }
    }
}

impl AsRawFd for AutoResetEvent {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

impl AsFd for AutoResetEvent {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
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
