use std::sync::Arc;
use std::thread;
use std::time::Duration;

use nova_autoreset_event::AutoResetEvent;

#[test]
fn test_autoreset_event() {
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

#[test]
fn test_wait_does_not_return_early() {
    let event = Arc::new(AutoResetEvent::new().unwrap());
    let event2 = event.clone();

    let start = std::time::Instant::now();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        event2.signal();
    });

    event.wait();
    let elapsed = start.elapsed();
    // Allow for a small margin of error, but it should definitely be close to 100ms
    assert!(
        elapsed >= Duration::from_millis(90),
        "Wait returned too early: {:?}",
        elapsed
    );
}

#[test]
fn test_try_wait() {
    let event = AutoResetEvent::new().unwrap();
    assert!(!event.try_wait());

    event.signal();
    assert!(event.try_wait());
    assert!(!event.try_wait());
}

#[test]
fn test_try_wait_for() {
    let event = Arc::new(AutoResetEvent::new().unwrap());
    assert!(!event.try_wait_for(Duration::from_millis(10)));

    let event2 = event.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        event2.signal();
    });

    assert!(event.try_wait_for(Duration::from_millis(1000)));
    assert!(!event.try_wait());
}

#[test]
fn test_try_wait_for_submillisecond() {
    let event = AutoResetEvent::new().unwrap();
    let timeout = Duration::from_micros(500);
    let start = std::time::Instant::now();
    assert!(!event.try_wait_for(timeout));
    assert!(start.elapsed() >= timeout);
}

#[test]
fn test_try_wait_for_huge_timeout() {
    let event = AutoResetEvent::new().unwrap();
    event.signal();
    assert!(event.try_wait_for(Duration::MAX));
}

#[cfg(feature = "tokio")]
mod async_listener_tests {
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use nova_autoreset_event::AutoResetEvent;

    #[tokio::test]
    async fn test_async_listener_basic() {
        let event = Arc::new(AutoResetEvent::new().unwrap());
        let listener = event.async_listener().unwrap();

        let event_clone = event.clone();
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            event_clone.signal();
        });

        listener.wait().await.unwrap();
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn test_async_listener_multiple_signals() {
        let event = Arc::new(AutoResetEvent::new().unwrap());
        let listener = event.async_listener().unwrap();

        for i in 0..3 {
            assert!(
                !event.try_wait(),
                "Event should not be signaled at start of iteration {}",
                i
            );

            let event_clone = event.clone();
            let handle = thread::spawn(move || {
                thread::sleep(Duration::from_millis(30));
                event_clone.signal();
            });

            listener.wait().await.unwrap();
            handle.join().unwrap();
        }
    }

    #[tokio::test]
    async fn test_async_listener_already_signaled() {
        let event = AutoResetEvent::new().unwrap();
        let listener = event.async_listener().unwrap();

        // Signal before awaiting
        event.signal();

        // Should return immediately
        listener.wait().await.unwrap();

        // Signal should have been consumed
        assert!(!event.try_wait());
    }

    #[tokio::test]
    async fn test_two_async_listeners() {
        let event = AutoResetEvent::new().unwrap();
        let first = event.async_listener().unwrap();
        let second = event.async_listener().unwrap();

        for listener in [&first, &second, &first] {
            event.signal();
            tokio::time::timeout(Duration::from_secs(2), listener.wait())
                .await
                .expect("listener did not wake")
                .unwrap();
        }
    }

    #[tokio::test]
    async fn test_async_listener_independent_from_event() {
        // Listener can be used independently; event is only borrowed, not consumed
        let event = AutoResetEvent::new().unwrap();
        let listener = event.async_listener().unwrap();

        event.signal();
        listener.wait().await.unwrap();

        // Event itself still usable
        event.signal();
        assert!(event.try_wait());
    }
}

#[cfg(unix)]
#[test]
fn test_fd_not_readable_after_wait_consumes() {
    use std::os::fd::{AsFd, AsRawFd};

    let event = AutoResetEvent::new().unwrap();
    event.signal();
    event.wait();

    let mut pollfd = libc::pollfd {
        fd: event.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let ret = unsafe { libc::poll(&mut pollfd, 1, 0) };
    assert_eq!(ret, 0, "fd still readable after wait() consumed the signal");
    assert_eq!(
        pollfd.revents & libc::POLLIN,
        0,
        "fd still readable after wait() consumed the signal"
    );
}

#[test]
fn test_many_signal_wait_cycles() {
    use std::sync::mpsc;

    let event = Arc::new(AutoResetEvent::new().unwrap());
    let (tx, rx) = mpsc::channel();
    let worker = {
        let event = event.clone();
        thread::spawn(move || {
            for _ in 0..100_000 {
                event.signal();
                assert!(event.try_wait());
            }
            let _ = tx.send(());
        })
    };

    rx.recv_timeout(Duration::from_secs(10))
        .expect("signal/try_wait cycles did not complete (signal blocked?)");
    worker.join().unwrap();
}

#[test]
fn test_multiple_signallers_coalesce() {
    let event = Arc::new(AutoResetEvent::new().unwrap());

    let threads: Vec<_> = (0..8)
        .map(|_| {
            let event = event.clone();
            thread::spawn(move || {
                for _ in 0..1_000 {
                    event.signal();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }

    assert!(event.try_wait(), "pending signal not consumed");
    assert!(
        !event.try_wait(),
        "multiple signals before a wait must coalesce into one"
    );
}

#[test]
fn test_multiple_waiters_exactly_one_wakes() {
    use std::sync::mpsc;

    let event = Arc::new(AutoResetEvent::new().unwrap());
    let (tx, rx) = mpsc::channel();
    let waiters: Vec<_> = (0..8)
        .map(|_| {
            let event = event.clone();
            let tx = tx.clone();
            thread::spawn(move || {
                event.wait();
                let _ = tx.send(());
            })
        })
        .collect();
    drop(tx);

    thread::sleep(Duration::from_millis(50));
    event.signal();
    rx.recv_timeout(Duration::from_secs(2))
        .expect("no waiter woke");

    thread::sleep(Duration::from_millis(200));
    assert!(
        rx.try_recv().is_err(),
        "one signal must wake exactly one waiter"
    );

    for _ in 0..7 {
        event.signal();
        rx.recv_timeout(Duration::from_secs(2))
            .expect("remaining waiter did not wake");
    }
    for waiter in waiters {
        waiter.join().unwrap();
    }
}

#[cfg(feature = "tokio")]
#[test]
fn test_async_wait_future_is_send() {
    fn assert_send<T: Send>(_: T) {}
    #[allow(dead_code)]
    fn check(event: &AutoResetEvent) {
        let listener = event.async_listener().unwrap();
        assert_send(async move { listener.wait().await });
    }
}

#[cfg(all(feature = "tokio", windows))]
#[tokio::test]
async fn test_cancelled_async_wait_keeps_signal() {
    use std::future::Future;
    use std::task::Poll;

    let event = AutoResetEvent::new().unwrap();
    let listener = event.async_listener().unwrap();
    event.signal();

    let mut future = Box::pin(listener.wait());
    std::future::poll_fn(|cx| {
        let _ = future.as_mut().poll(cx);
        Poll::Ready(())
    })
    .await;
    thread::sleep(Duration::from_millis(50));
    drop(future);

    assert!(event.try_wait());
}

#[cfg(all(feature = "tokio", unix))]
#[tokio::test(flavor = "current_thread")]
async fn test_async_listener_consumed_signal_does_not_block() {
    use std::time::Duration;

    let event = AutoResetEvent::new().unwrap();
    let listener = event.async_listener().unwrap();

    // Consume a signal synchronously: a later async wait must stay pending,
    // not busy-return or block the executor.
    event.signal();
    assert!(event.try_wait());

    let result = tokio::time::timeout(Duration::from_millis(100), listener.wait()).await;
    assert!(
        result.is_err(),
        "wait returned without a signal: {result:?}"
    );

    event.signal();
    listener.wait().await.unwrap();
    assert!(!event.try_wait());
}

#[cfg(all(feature = "tokio", unix))]
#[tokio::test(flavor = "current_thread")]
async fn test_async_listener_competing_consumer() {
    use std::time::Duration;

    for _ in 0..20 {
        let event = Arc::new(AutoResetEvent::new().unwrap());
        let listener = event.async_listener().unwrap();

        event.signal();
        // Steal the signal synchronously after readiness may have fired.
        assert!(event.try_wait());

        let result = tokio::time::timeout(Duration::from_millis(20), listener.wait()).await;
        assert!(result.is_err(), "wait consumed a stolen signal");

        event.signal();
        listener.wait().await.unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_tokio() {
    use std::io;
    use std::os::fd::AsFd;

    let event = Arc::new(AutoResetEvent::new().unwrap());

    // Create AsyncFd once - it should be reused for multiple signals.
    // SAFETY: the BorrowedFd is tied to `event`, which outlives async_fd.
    let async_fd = unsafe { tokio::io::unix::AsyncFd::register(event.as_fd()) }
        .map_err(io::Error::from)
        .unwrap();

    // Test multiple signals
    for i in 0..3 {
        assert!(
            !event.try_wait(),
            "Event should not be signaled at start of iteration {}",
            i
        );

        let event_clone = event.clone();

        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            event_clone.signal();
        });

        // Wait for readability (this just tells us the event was signaled)
        let mut guard = async_fd.readable().await.unwrap();

        // Use wait() to properly consume the signal
        // wait() will not block because we know the event is signaled
        event.wait();

        // Clear the readiness so we can wait again
        guard.clear_ready();

        thread.join().unwrap();
    }
}
