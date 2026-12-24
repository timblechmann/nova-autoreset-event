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

struct WaitRegistration {
    data_ptr: *mut CallbackData,
    wait_handle: HANDLE,
}

impl Drop for WaitRegistration {
    fn drop(&mut self) {
        // SAFETY: INVALID_HANDLE_VALUE blocks until all in-flight callbacks
        // complete, after which the thread pool no longer accesses data_ptr.
        unsafe {
            UnregisterWaitEx(self.wait_handle, INVALID_HANDLE_VALUE as HANDLE);
        }
        // SAFETY: callback completion is guaranteed above; ownership of the
        // box is regained here.
        let _ = unsafe { Box::from_raw(self.data_ptr) };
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
    #[cfg_attr(docsrs, doc(cfg(feature = "tokio")))]
    pub async fn wait(&self) -> io::Result<()> {
        let (tx, rx) = oneshot::channel::<()>();

        // Heap-allocate the callback state; ownership transfers to the callback
        let data = Box::new(CallbackData { sender: Some(tx) });
        let data_ptr = Box::into_raw(data) as PVOID;

        let handle = self.event.as_raw_handle() as HANDLE;

        // RegisterWaitForSingleObject writes the registration handle here synchronously
        let mut wait_handle: HANDLE = ptr::null_mut();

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
            // Registration failed — reclaim the data box so it doesn't leak
            let _ = unsafe { Box::from_raw(data_ptr as *mut CallbackData) };
            return Err(io::Error::last_os_error());
        }

        // Cleanup runs here on completion and in Drop if the future is
        // cancelled while awaiting.
        let registration = WaitRegistration {
            data_ptr: data_ptr as *mut CallbackData,
            wait_handle,
        };

        // Await the signal
        let result = rx.await;

        drop(registration);

        match result {
            Ok(()) => Ok(()),
            Err(_) => Err(io::Error::new(
                io::ErrorKind::Other,
                "async_listener wait cancelled",
            )),
        }
    }
}
