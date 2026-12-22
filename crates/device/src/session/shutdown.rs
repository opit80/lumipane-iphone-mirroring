//! Letting go of the phone when Lumipane closes. Without it iOS goes on sharing
//! its screen with a PC that is gone, and apps that refuse to run while the
//! screen is shared stay blocked.

use super::*;

fn shutdown_network(
    want: watch::Sender<bool>,
    worker: std::thread::JoinHandle<()>,
    timeout: Duration,
) -> bool {
    want.send_replace(false);
    // Closing the last sender makes the disconnected session loop return.
    drop(want);
    wait_for_shutdown(worker, timeout)
}

fn wait_for_shutdown(worker: std::thread::JoinHandle<()>, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while !worker.is_finished() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            tracing::warn!("network shutdown timed out; detaching with session resources retained");
            return false;
        }
        std::thread::sleep(left.min(Duration::from_millis(2)));
    }
    if worker.join().is_err() {
        tracing::error!("network shutdown worker panicked");
        return false;
    }
    true
}

impl DeviceHandle {
    /// Stop the stream on the phone, stop reconnecting, and wait for the
    /// network runtime (on Linux including lockdown StopSession/TLS cleanup).
    /// A timeout detaches the still-owning worker.
    pub fn shutdown(self, timeout: Duration) -> bool {
        shutdown_network(self.want, self._thread, timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_waits_for_disconnect_and_session_destructors() {
        use std::sync::mpsc as channel;
        let (want, mut receiver) = watch::channel(true);
        let (closing, closed) = channel::channel();
        let (release, wait) = channel::channel();
        let worker = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                turned_off(receiver.clone()).await;
                assert!(!*receiver.borrow_and_update());
                assert!(receiver.changed().await.is_err(), "reconnect sender closed");
            });
            struct Cleanup(channel::Sender<()>, channel::Receiver<()>);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    self.0.send(()).unwrap();
                    self.1.recv().unwrap();
                }
            }
            // Stand in for the runtime's StopSession/TLS destructors.
            let _cleanup = Cleanup(closing, wait);
        });
        let (send, done) = channel::channel();
        let shutdown = std::thread::spawn(move || {
            send.send(shutdown_network(want, worker, Duration::from_secs(2)))
                .unwrap();
        });
        closed.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(done.recv_timeout(Duration::from_millis(20)).is_err());
        release.send(()).unwrap();
        assert!(done.recv_timeout(Duration::from_secs(1)).unwrap());
        shutdown.join().unwrap();
    }

    #[test]
    fn shutdown_timeout_retains_session_on_detached_worker() {
        use std::sync::mpsc as channel;
        let (want, _) = watch::channel(true);
        let session = Arc::new(());
        let retained = Arc::downgrade(&session);
        let (release, wait) = channel::channel();
        let (send, done) = channel::channel();
        let worker = std::thread::spawn(move || {
            wait.recv().unwrap();
            drop(session);
            send.send(()).unwrap();
        });
        let start = std::time::Instant::now();
        assert!(!shutdown_network(want, worker, Duration::from_millis(10)));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(retained.upgrade().is_some());
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(retained.upgrade().is_none());
    }

    /// Turning off waits for a stream that is just being started, so that it
    /// can be stopped, but not for a phone that never answers.
    #[tokio::test]
    async fn turning_off_waits_for_a_starting_stream() {
        let (want, rx) = watch::channel(true);
        let starting = AtomicBool::new(true);
        want.send_replace(false);
        let begun = tokio::time::Instant::now();
        tokio::join!(turned_off_between(rx.clone(), &starting), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            starting.store(false, Ordering::Relaxed);
        });
        let waited = begun.elapsed();
        assert!(waited >= Duration::from_millis(300) && waited < START_GRACE, "{waited:?}");

        starting.store(true, Ordering::Relaxed);
        let begun = tokio::time::Instant::now();
        turned_off_between(rx, &starting).await;
        assert!(begun.elapsed() >= START_GRACE && begun.elapsed() < START_GRACE * 2);
    }
}
