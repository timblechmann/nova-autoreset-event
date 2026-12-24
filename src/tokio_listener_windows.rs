use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use tokio::sync::oneshot;

use winapi::shared::minwindef::ULONG;
use winapi::um::handleapi::INVALID_HANDLE_VALUE;
use winapi::um::threadpoollegacyapiset::UnregisterWaitEx;
use winapi::um::winbase::RegisterWaitForSingleObject;
use winapi::um::winnt::{BOOLEAN, HANDLE, PVOID, WT_EXECUTEONLYONCE};

use crate::AutoResetEvent;

struct CallbackData {
    sender: Option<oneshot::Sender<()>>,
}

unsafe extern "system" fn wait_callback(ctx: PVOID, _timed_out: BOOLEAN) {
    // SAFETY: we Box::into_raw'd this pointer and own it here
    let data = unsafe { &mut *(ctx as *mut CallbackData) };
    if let Some(tx) = data.sender.take() {
        let _ = tx.send(());
    }
}

struct WaitRegistration<'a> {
    event: &'a AutoResetEvent,
    data_ptr: *mut CallbackData,
    wait_handle: HANDLE,
    delivered: bool,
}

// SAFETY: the wait handle and callback data are not tied to the creating
// thread, and only this struct releases them.
unsafe impl Send for WaitRegistration<'_> {}

impl<'a> WaitRegistration<'a> {
    fn new(event: &'a AutoResetEvent) -> io::Result<(Self, oneshot::Receiver<()>)> {
        let (tx, rx) = oneshot::channel::<()>();

        // Heap-allocate the callback state; ownership transfers to the callback
        let data = Box::new(CallbackData { sender: Some(tx) });
        let data_ptr = Box::into_raw(data) as PVOID;

        let handle = event.as_raw_handle() as HANDLE;

        // RegisterWaitForSingleObject writes the registration handle here synchronously
        let mut wait_handle: HANDLE = ptr::null_mut();

        // SAFETY: wait_handle is a valid out-pointer; handle, callback and
        // data_ptr remain valid for the registration's lifetime.
        let res = unsafe {
            RegisterWaitForSingleObject(
                &mut wait_handle,
                handle,
                Some(wait_callback),
                data_ptr,
                u32::MAX as ULONG, // INFINITE
                WT_EXECUTEONLYONCE,
            )
        };

        if res == 0 {
            // Registration failed — reclaim the data box so it doesn't leak.
            // SAFETY: registration failed, so the callback will never run.
            let _ = unsafe { Box::from_raw(data_ptr as *mut CallbackData) };
            return Err(io::Error::last_os_error());
        }

        let registration = Self {
            event,
            data_ptr: data_ptr as *mut CallbackData,
            wait_handle,
            delivered: false,
        };
        Ok((registration, rx))
    }
}

impl Drop for WaitRegistration<'_> {
    fn drop(&mut self) {
        // SAFETY: INVALID_HANDLE_VALUE blocks until all in-flight callbacks
        // complete.
        let res = unsafe { UnregisterWaitEx(self.wait_handle, INVALID_HANDLE_VALUE as HANDLE) };
        if res == 0 {
            // The callback may still run: leak the data instead of freeing it.
            return;
        }
        // SAFETY: no callback can run anymore, so ownership of the box is ours.
        let data = unsafe { Box::from_raw(self.data_ptr) };
        // The callback consumed the signal but nobody observed it: restore it.
        if !self.delivered && data.sender.is_none() {
            self.event.signal();
        }
    }
}

/// An async listener for an [`AutoResetEvent`] that integrates with the tokio runtime.
///
/// Obtained via [`AutoResetEvent::async_listener`]. The listener borrows the event and cannot
/// outlive it.
///
/// On Windows, each call to [`wait`](Self::wait) registers a one-shot wait with the Windows
/// thread pool via `RegisterWaitForSingleObject`. No tokio thread is blocked.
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
}

impl<'a> AutoResetEventAsyncListener<'a> {
    pub(crate) fn new(event: &'a AutoResetEvent) -> io::Result<Self> {
        Ok(Self { event })
    }

    /// Asynchronously waits for the event to be signalled.
    ///
    /// Returns once the event has been signalled and the signal consumed. If the event is already
    /// in the signalled state when this is called, it returns immediately.
    ///
    /// This method is cancel safe: dropping the future does not lose a signal.
    #[cfg_attr(docsrs, doc(cfg(feature = "tokio")))]
    pub async fn wait(&self) -> io::Result<()> {
        let (mut registration, rx) = WaitRegistration::new(self.event)?;
        rx.await
            .map_err(|_| io::Error::other("async_listener wait cancelled"))?;
        registration.delivered = true;
        Ok(())
    }
}
