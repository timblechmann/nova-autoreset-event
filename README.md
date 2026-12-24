# `nova-autoreset-event`

[![CI](https://github.com/timblechmann/nova-autoreset-event/workflows/CI/badge.svg)](https://github.com/timblechmann/nova-autoreset-event/actions)
[![Crates.io](https://img.shields.io/crates/v/nova-autoreset-event.svg)](https://crates.io/crates/nova-autoreset-event)
[![Documentation](https://docs.rs/nova-autoreset-event/badge.svg)](https://docs.rs/nova-autoreset-event)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

A cross-platform autoreset event primitive. An autoreset event is a
synchronization primitive that can be used to signal between threads.
When a thread waits on an unsignalled event, it will block until another
thread signals the event. When an event is signalled, it will wake up
exactly one waiting thread and then automatically reset to the
unsignalled state. If an event is signalled and no threads are waiting,
it will remain in the signalled state until a thread waits on it.

This crate provides a cross-platform implementation of an autoreset
event. It is implemented using Win32 `CreateEvent` on Windows,
`eventfd` on Linux, `kqueue` on macOS/BSD, and a pipe-based fallback on
other platforms. The `eventfd`, `kqueue` and `pipe` implementations
implement `AsFd` and `AsRawFd`, while the Win32 implementation
implements `AsHandle` and `AsRawHandle`.

## Usage

```rust
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use nova_autoreset_event::AutoResetEvent;

fn main() {
    let event = Arc::new(AutoResetEvent::new().unwrap());

    let thread = {
        let event = event.clone();

        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            event.signal();
        })
    };

    event.wait();

    thread.join().unwrap();
}
```

## Tokio integration

With the `tokio` feature enabled, `AutoResetEvent::async_listener()`
returns a listener that awaits the event within the tokio runtime
without blocking an executor thread. On Unix it uses
`tokio::io::unix::AsyncFd`; on Windows it uses
`RegisterWaitForSingleObject`:

```rust
use nova_autoreset_event::AutoResetEvent;

#[tokio::main]
async fn main() {
    let event = AutoResetEvent::new().unwrap();
    let listener = event.async_listener().unwrap();

    // In another task/thread: event.signal();
    listener.wait().await.unwrap();
}
```

On Unix, the underlying file descriptor exposed via `AsFd`/`AsRawFd`
may be polled for readiness (e.g. with your own `AsyncFd`), but only
`wait()`, `try_wait()` or the async listener should consume a signal —
reading from the descriptor directly steals the signal from waiters.
