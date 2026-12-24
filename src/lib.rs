#![cfg_attr(docsrs, feature(doc_cfg))]

//! An autoreset event primitive.
//!
//! An autoreset event is a synchronization primitive that can be used to signal between threads.
//! When a thread waits on an unsignalled event, it will block until another thread signals the
//! event. When an event is signalled, it will wake up exactly one waiting thread and then
//! automatically reset to the unsignalled state. If an event is signalled and no threads are
//! waiting, it will remain in the signalled state until a thread waits on it. Multiple signals
//! before a wait coalesce into a single wakeup.
//!
//! This crate provides a cross-platform implementation of an autoreset event. It is implemented
//! using Win32 `CreateEvent` on Windows, `eventfd` on Linux, `kqueue` on macOS/BSD, and a
//! pipe-based fallback on other platforms. The `eventfd`, `kqueue` and `pipe` implementations
//! implement `AsFd` and `AsRawFd`, while the Win32 implementation implements `AsHandle` and
//! `AsRawHandle`. The Unix file descriptor may be polled for readiness, but only
//! [`AutoResetEvent::wait`], [`AutoResetEvent::try_wait`] or the async listener may consume a
//! signal; reading the descriptor directly steals the signal from waiters.
//!
//! # Example
//!
//! ```
//! use std::sync::Arc;
//! use std::thread;
//! use std::time::Duration;
//!
//! use nova_autoreset_event::AutoResetEvent;
//!
//! let event = Arc::new(AutoResetEvent::new().unwrap());
//!
//! let thread = {
//!     let event = event.clone();
//!     thread::spawn(move || {
//!         thread::sleep(Duration::from_millis(10));
//!         event.signal();
//!     })
//! };
//!
//! event.wait();
//! thread.join().unwrap();
//! ```
//!
//! # Async / tokio integration
//!
#![cfg_attr(
    feature = "tokio",
    doc = "With the `tokio` feature enabled, [`AutoResetEvent::async_listener`] returns an \
           [`AutoResetEventAsyncListener`] that provides an `async fn wait()` method integrated \
           with the tokio runtime. On Unix platforms this uses `tokio::io::unix::AsyncFd`; on \
           Windows it uses `RegisterWaitForSingleObject` so no tokio thread is blocked."
)]
#![cfg_attr(
    not(feature = "tokio"),
    doc = "With the `tokio` feature enabled, `AutoResetEvent::async_listener()` returns an \
           `AutoResetEventAsyncListener` for awaiting the event within the tokio runtime."
)]

#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
mod linux;
#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
pub use linux::AutoResetEvent;

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
mod kqueue;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
pub use kqueue::AutoResetEvent;

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "visionos",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))
))]
mod pipe;
#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "visionos",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))
))]
pub use pipe::AutoResetEvent;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::AutoResetEvent;

#[cfg(not(any(unix, windows)))]
compile_error!("nova-autoreset-event is not supported on this platform");

// Async listener — tokio feature
#[cfg(all(feature = "tokio", unix))]
mod tokio_listener_unix;
#[cfg(all(feature = "tokio", unix))]
#[cfg_attr(docsrs, doc(cfg(feature = "tokio")))]
pub use tokio_listener_unix::AutoResetEventAsyncListener;

#[cfg(all(feature = "tokio", windows))]
mod tokio_listener_windows;
#[cfg(all(feature = "tokio", windows))]
#[cfg_attr(docsrs, doc(cfg(feature = "tokio")))]
pub use tokio_listener_windows::AutoResetEventAsyncListener;
