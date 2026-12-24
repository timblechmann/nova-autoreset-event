use std::io;
use std::os::fd::{AsFd, OwnedFd};

use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

use crate::AutoResetEvent;

/// An async listener for an [`AutoResetEvent`] that integrates with the tokio runtime.
///
/// Obtained via [`AutoResetEvent::async_listener`]. The listener borrows the event and cannot
/// outlive it. Multiple listeners can be created from the same event, each with its own
/// [`AsyncFd`] registration.
///
/// # Example
///
/// ```no_run
/// # #[tokio::main]
/// # async fn main() {
/// use nova_autoreset_event::AutoResetEvent;
///
/// let event = AutoResetEvent::new().unwrap();
/// let listener = event.async_listener().unwrap();
///
/// // In another task/thread: event.signal();
/// listener.wait().await.unwrap();
/// # }
/// ```
#[cfg_attr(docsrs, doc(cfg(feature = "tokio")))]
pub struct AutoResetEventAsyncListener<'a> {
    event: &'a AutoResetEvent,
    async_fd: AsyncFd<OwnedFd>,
}

impl<'a> AutoResetEventAsyncListener<'a> {
    pub(crate) fn new(event: &'a AutoResetEvent) -> io::Result<Self> {
        let fd = event.as_fd().try_clone_to_owned()?;
        // SAFETY: the AsyncFd owns the duplicated fd, so it stays open and
        // unchanged for as long as it is registered.
        let async_fd = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) }
            .map_err(io::Error::from)?;
        Ok(Self { event, async_fd })
    }

    /// Asynchronously waits for the event to be signalled.
    ///
    /// Returns once the event has been signalled and the signal consumed. If the event is already
    /// in the signalled state when this is called, it returns immediately.
    #[cfg_attr(docsrs, doc(cfg(feature = "tokio")))]
    pub async fn wait(&self) -> io::Result<()> {
        loop {
            let mut guard = self.async_fd.readable().await?;
            // Another consumer may have taken the signal after readiness
            // fired; only consume without blocking.
            if self.event.try_wait() {
                guard.clear_ready();
                return Ok(());
            }
            guard.clear_ready();
        }
    }
}
