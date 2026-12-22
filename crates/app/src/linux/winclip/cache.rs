//! Latest-selection mailbox. No selection conversion runs under its mutex.
use super::WinClip;
use std::sync::{Arc, Condvar, Mutex};

#[derive(Clone, Copy)]
pub(super) struct Request {
    pub sequence: u32,
    pub owner: u32,
}

#[derive(Default)]
struct State {
    sequence: u32,
    pending: Option<Request>,
    ready: bool,
    content: Option<WinClip>,
    stopped: bool,
}

#[derive(Default)]
pub(super) struct Cache {
    state: Mutex<State>,
    wake: Condvar,
}

impl Cache {
    pub fn request(&self, sequence: u32, owner: u32) {
        let mut s = self.state.lock().unwrap();
        s.sequence = sequence;
        s.pending = Some(Request { sequence, owner });
        s.ready = false;
        s.content = None;
        self.wake.notify_one();
    }

    pub fn complete(&self, sequence: u32, content: Option<WinClip>) -> bool {
        let mut s = self.state.lock().unwrap();
        if sequence != s.sequence {
            return false;
        }
        s.content = content;
        s.ready = true;
        true
    }

    pub fn ready(&self, sequence: u32) -> bool {
        let s = self.state.lock().unwrap();
        s.sequence == sequence && s.ready
    }

    pub fn read(&self, sequence: u32) -> Option<WinClip> {
        let s = self.state.lock().unwrap();
        (s.sequence == sequence && s.ready)
            .then(|| s.content.clone())
            .flatten()
    }

    pub fn start(
        self: &Arc<Self>,
        read: impl Fn(Request) -> Option<WinClip> + Send + 'static,
        complete: impl Fn(u32, Option<WinClip>) + Send + 'static,
    ) -> std::io::Result<std::thread::JoinHandle<()>> {
        let cache = self.clone();
        std::thread::Builder::new()
            .name("x11-clipboard-read".into())
            .spawn(move || {
                loop {
                    let request = {
                        let mut s = cache.state.lock().unwrap();
                        while s.pending.is_none() && !s.stopped {
                            s = cache.wake.wait(s).unwrap();
                        }
                        if s.stopped {
                            return;
                        }
                        s.pending.take().unwrap()
                    };
                    complete(request.sequence, read(request));
                }
            })
    }

    #[cfg(test)]
    fn stop(&self) {
        self.state.lock().unwrap().stopped = true;
        self.wake.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn slow_owner_does_not_block_ui_and_only_latest_sequence_is_delivered() {
        let cache = Arc::new(Cache::default());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let completed = cache.clone();
        let ui_thread = std::thread::current().id();
        let worker = cache
            .start(
                move |request| {
                    assert_ne!(std::thread::current().id(), ui_thread);
                    if request.sequence == 1 {
                        started_tx.send(()).unwrap();
                        release_rx.recv().unwrap(); // A selection owner that never answers.
                    }
                    Some(WinClip::Text(request.owner.to_string()))
                },
                move |seq, content| {
                    if completed.complete(seq, content) {
                        done_tx.send(seq).unwrap();
                    }
                },
            )
            .unwrap();
        cache.request(1, 101);
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        // All UI operations finish while the owner is still blocked. The
        // timeout below is only for test failure; it never releases the owner.
        assert!(cache.read(1).is_none());
        assert!(!cache.ready(1));
        cache.request(2, 102);
        cache.request(3, 103);
        assert!(cache.read(3).is_none());
        assert!(done_rx.try_recv().is_err());
        release_tx.send(()).unwrap();
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(2)).unwrap(), 3);
        assert!(done_rx.try_recv().is_err());
        assert!(cache.read(1).is_none());
        assert!(matches!(cache.read(3), Some(WinClip::Text(t)) if t == "103"));
        cache.stop();
        worker.join().unwrap();
    }

    #[test]
    fn empty_or_private_result_is_ready_but_pending_result_is_not() {
        let cache = Cache::default();
        cache.request(1, 10);
        assert!(!cache.ready(1));
        assert!(cache.complete(1, None));
        assert!(cache.ready(1));
        cache.request(2, 10); // The same XID can own a different copy.
        assert!(!cache.ready(1));
        assert!(!cache.complete(1, Some(WinClip::Text("stale".into()))));
        assert!(!cache.ready(2));
    }
}
