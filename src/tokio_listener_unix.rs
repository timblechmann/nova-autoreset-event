use std::io;
use std::os::fd::AsFd;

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
pub struct AutoResetEventAsyncListener<'a> {
    event: &'a AutoResetEvent,
    async_fd: AsyncFd<std::os::fd::BorrowedFd<'a>>,
}

impl<'a> AutoResetEventAsyncListener<'a> {
    pub(crate) fn new(event: &'a AutoResetEvent) -> io::Result<Self> {
        Ok(Self {
            event,
            async_fd: AsyncFd::new(event.as_fd())?,
        })
    }

    /// Asynchronously waits for the event to be signalled.
    ///
    /// Returns once the event has been signalled and the signal consumed. If the event is already
    /// in the signalled state when this is called, it returns immediately.
    pub async fn wait(&self) -> io::Result<()> {
        let mut guard = self.async_fd.readable().await?;
        // FD is ready — this won't block
        self.event.wait();
        // Clear tokio's cached readiness so the next call re-polls
        guard.clear_ready();
        Ok(())
    }
}
