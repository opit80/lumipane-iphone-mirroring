//! Process-lifetime signal bridge. Keep handlers installed through App drops and
//! atexit (including instance IPC cleanup), so a second signal can break a hang.
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    thread,
};

use winit::event_loop::EventLoopProxy;

const JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Linux-only cancellation for the decode thread. It exits at its next input,
/// discarding any queued backlog, even if the device runtime still owns the
/// original sender; a retained sender wakes it when idle.
#[derive(Default)]
pub(crate) struct Workers {
    decoders: Vec<(
        std::sync::Arc<video::DecodeQueue>,
        std::sync::mpsc::Sender<video::DecoderInput>,
    )>,
    deadline: Option<std::time::Instant>,
    recorders: Vec<thread::JoinHandle<()>>,
}

impl Workers {
    /// Retain recordings already stopped with F7 but still writing their moov.
    pub(crate) fn recording_stopped(&mut self, worker: Option<thread::JoinHandle<()>>) {
        let (mut finished, pending) = self.recorders.drain(..).partition(|t| t.is_finished());
        join_until(&mut finished, std::time::Instant::now());
        self.recorders = pending;
        self.recorders.extend(worker);
    }

    pub(crate) fn decoder_input(
        &mut self,
        queue: std::sync::Arc<video::DecodeQueue>,
        wake: std::sync::mpsc::Sender<video::DecoderInput>,
    ) {
        self.decoders.push((queue, wake));
    }

    #[cfg(test)]
    fn finish(
        &self,
        slot: &video::FrameSlot,
        threads: &mut Vec<thread::JoinHandle<()>>,
        timeout: std::time::Duration,
    ) {
        self.finish_until(slot, threads, std::time::Instant::now() + timeout);
    }

    fn finish_until(
        &self,
        slot: &video::FrameSlot,
        threads: &mut Vec<thread::JoinHandle<()>>,
        deadline: std::time::Instant,
    ) {
        slot.quit();
        // Keep the decode channel open until presentation has released its
        // imported images and surface. Both queues share a VkDevice in the
        // opt-in zero-copy path, retained by Arc until the final FFmpeg frame.
        if let Some(index) = threads
            .iter()
            .position(|t| t.thread().name() == Some("present"))
        {
            join_until(&mut vec![threads.remove(index)], deadline);
        }
        for (queue, wake) in &self.decoders {
            queue.stop();
            let _ = wake.send(video::DecoderInput::Reset);
        }
        join_until(threads, deadline);
    }
}

/// Join only after the thread has finished, including its local destructors.
/// One deadline covers the whole group; a wedged driver must not hang the UI
/// forever. A timed-out handle is detached, with its name logged for diagnosis.
pub(crate) fn join_workers(
    threads: &mut Vec<thread::JoinHandle<()>>,
    timeout: std::time::Duration,
) {
    join_until(threads, std::time::Instant::now() + timeout);
}

pub(crate) fn join_until(threads: &mut Vec<thread::JoinHandle<()>>, deadline: std::time::Instant) {
    use std::time::{Duration, Instant};
    for worker in threads.drain(..) {
        while !worker.is_finished() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(2)));
        }
        let name = worker.thread().name().unwrap_or("unnamed").to_owned();
        if !worker.is_finished() {
            tracing::error!(thread = name, "shutdown join timed out; continuing cleanup");
        } else if worker.join().is_err() {
            tracing::error!(thread = name, "shutdown joined a panicked worker");
        } else {
            tracing::debug!(thread = name, "shutdown worker joined");
        }
    }
}

/// Move every potentially blocking destructor onto its owning cleanup worker.
/// Dropping a timed-out handle leaves these resources alive on that worker.
pub(crate) fn cleanup_worker(
    name: &str,
    cleanup: impl FnOnce() + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name(name.into())
        .spawn(cleanup)
        .expect("spawn shutdown cleanup worker")
}

impl crate::App {
    pub(crate) fn shutdown_linux(&mut self) {
        // Also used after event-loop errors / partial startup and by Drop. The
        // native owner is retained in self.window throughout. run_app_on_demand
        // borrows the event loop, keeping its X connection alive on errors too.
        if self.linux_shutdown.deadline.is_some() {
            return;
        }
        let deadline = *self
            .linux_shutdown
            .deadline
            .get_or_insert_with(|| std::time::Instant::now() + JOIN_TIMEOUT);
        self.slot.quit();
        // Stop producers immediately; finalize the MP4 before spending budget
        // on other joins. The recorder owns its writer, even when detached.
        let mut recording = std::mem::take(&mut self.linux_shutdown.recorders);
        self.shared.recording.lock().unwrap().take();
        if let Some(rec) = self.recording.take() {
            recording.extend(rec.stop());
        }
        let mut cleanup = Vec::new();
        if let Some(device) = self.device.take() {
            device.set_connected(false);
            let timeout = deadline
                .saturating_duration_since(std::time::Instant::now())
                .min(std::time::Duration::from_secs(2));
            cleanup.push(cleanup_worker("device-shutdown", move || {
                device.shutdown(timeout);
            }));
        }
        self.screenshot_pending = None;
        let mut editors = std::mem::take(&mut self.screenshot_editors);
        let panel = self.panel.take();
        let bar = self.bar.take();
        if panel.is_some() || bar.is_some() || self.window.is_some() {
            let owner = self.window.clone();
            cleanup.push(cleanup_worker("auxiliary-shutdown", move || {
                // Keep the native owner alive through all auxiliary destructors.
                let _owner = owner;
                editors.shutdown();
                drop(panel);
                drop(bar);
            }));
        } else {
            cleanup.push(cleanup_worker("editor-shutdown", move || {
                editors.shutdown()
            }));
        }
        self.orientation_watch.take();
        join_until(&mut recording, deadline);
        // Registration order is present, then decode. Present releases
        // its GPU work/surface first. Decode then releases FFmpeg pools; retained
        // slot frames and the app's shared device token are released afterwards.
        self.linux_shutdown
            .finish_until(&self.slot, &mut self.threads, deadline);
        join_until(&mut cleanup, deadline);
        let slot = self.slot.clone();
        let gpu = self.gpu.take();
        let mut cleanup = vec![cleanup_worker("gpu-shutdown", move || {
            // Releasing the final imported frame can call into the GPU driver.
            slot.clear();
            drop(gpu);
        })];
        join_until(&mut cleanup, deadline);
        self.display = None;
        self.tray = None;
    }
}

impl Drop for crate::App {
    fn drop(&mut self) {
        self.shutdown_linux();
    }
}

const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
// Static ownership deliberately lasts until process exit: an in-flight handler
// must never write to a closed descriptor that another thread could reuse.
static PIPE: OnceLock<[OwnedFd; 2]> = OnceLock::new();
static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
static RECEIVED: AtomicBool = AtomicBool::new(false);

/// Set by the signal handler before winit can process the Terminate event.
pub(crate) fn requested() -> bool {
    RECEIVED.load(Ordering::Relaxed)
}

pub fn install(proxy: EventLoopProxy<crate::UserEvent>) -> io::Result<()> {
    install_with(move || {
        let _ = proxy.send_event(crate::UserEvent::Terminate);
    })
}

extern "C" fn handle_signal(signal: libc::c_int) {
    // Linux atomics here are lock-free. No allocation, locks, logging or winit
    // calls are allowed in this handler. Preserve the interrupted thread's errno.
    // SAFETY: errno is thread-local; write and _exit are async-signal-safe. The
    // published fd stays open for the rest of the process, and byte is readable.
    unsafe {
        let errno = libc::__errno_location();
        let saved_errno = *errno;
        if RECEIVED.swap(true, Ordering::Relaxed) {
            libc::_exit(128 + signal);
        }
        let byte = signal as u8;
        loop {
            if libc::write(
                WRITE_FD.load(Ordering::Acquire),
                (&byte as *const u8).cast(),
                1,
            ) == 1
            {
                break;
            }
            if *errno != libc::EINTR {
                // Only one byte is ever queued. A full/broken pipe therefore
                // means the bridge failed; do not silently swallow termination.
                libc::_exit(128 + signal);
            }
        }
        *errno = saved_errno;
    }
}

fn install_with(notify: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let mut fds = [-1; 2];
    // SAFETY: pipe2 initializes both entries on success. Each descriptor then
    // gets exactly one OwnedFd owner. CLOEXEC keeps them out of child programs.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let pipe = unsafe { [OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])] };
    // Only the handler's writer is nonblocking; the watcher sleeps in read.
    // SAFETY: the write descriptor is open and F_SETFL takes an integer flag.
    if unsafe { libc::fcntl(pipe[1].as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    PIPE.set(pipe).map_err(|_| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "shutdown bridge already installed",
        )
    })?;
    WRITE_FD.store(fds[1], Ordering::Release);

    // SAFETY: zero is a valid initial sigaction, then all required fields and
    // the signal mask are initialized before passing it to sigaction.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handle_signal as *const () as usize;
    action.sa_flags = libc::SA_RESTART;
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
        for signal in SIGNALS {
            libc::sigaddset(&mut action.sa_mask, signal);
        }
    }
    let mut previous = Vec::new();
    let setup = (|| {
        for signal in SIGNALS {
            let mut old = std::mem::MaybeUninit::uninit();
            // SAFETY: action and old point to valid sigaction storage. old is
            // initialized only on success and retained for setup rollback.
            if unsafe { libc::sigaction(signal, &action, old.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            previous.push((signal, unsafe { old.assume_init() }));
        }
        thread::Builder::new()
            .name("shutdown".into())
            .spawn(move || {
                let mut byte = 0u8;
                loop {
                    // SAFETY: the read end remains open in PIPE and byte is
                    // writable. A blocking read uses no CPU while idle.
                    let n = unsafe { libc::read(fds[0], (&mut byte as *mut u8).cast(), 1) };
                    if n == 1 {
                        notify();
                        break;
                    }
                    if n == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
            })?;
        Ok(())
    })();
    if setup.is_err() {
        for (signal, old) in previous.into_iter().rev() {
            // SAFETY: these are the dispositions saved by successful installs.
            unsafe { libc::sigaction(signal, &old, std::ptr::null_mut()) };
        }
    }
    setup
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{process::Command, sync::mpsc, time::Duration};

    const CHILD: &str = "LUMIPANE_SHUTDOWN_TEST_CHILD";
    const HELPER: &str = "shutdown::tests::signal_child";

    #[test]
    fn recording_and_auxiliary_cleanup_share_one_deadline_and_keep_resources() {
        use std::sync::Arc;
        let (release_recording, recording_blocked) = mpsc::channel();
        let (release_auxiliary, auxiliary_blocked) = mpsc::channel();
        let writer = Arc::new(());
        let window = Arc::new(());
        let writer_alive = Arc::downgrade(&writer);
        let window_alive = Arc::downgrade(&window);
        let (send, done) = mpsc::channel();
        let recorded = send.clone();
        let mut recording = vec![cleanup_worker("recorder", move || {
            recording_blocked.recv().unwrap();
            drop(writer);
            recorded.send(()).unwrap();
        })];
        let mut auxiliary = vec![cleanup_worker("auxiliary", move || {
            auxiliary_blocked.recv().unwrap();
            drop(window);
            send.send(()).unwrap();
        })];
        let deadline = std::time::Instant::now() + Duration::from_millis(10);
        join_until(&mut recording, deadline);
        assert!(std::time::Instant::now() >= deadline);
        // Later cleanup inherits the spent budget and must return immediately.
        let start = std::time::Instant::now();
        join_until(&mut auxiliary, deadline);
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(recording.is_empty() && auxiliary.is_empty());
        assert!(writer_alive.upgrade().is_some());
        assert!(window_alive.upgrade().is_some());
        release_recording.send(()).unwrap();
        release_auxiliary.send(()).unwrap();
        for _ in 0..2 {
            done.recv_timeout(Duration::from_secs(1)).unwrap();
        }
        assert!(writer_alive.upgrade().is_none());
        assert!(window_alive.upgrade().is_none());
    }

    #[test]
    fn shutdown_drops_renderer_then_decoder_before_native_owner() {
        use std::sync::{Arc, Mutex, Weak};
        struct Resource(&'static str, Arc<Mutex<Vec<&'static str>>>, Weak<()>);
        impl Drop for Resource {
            fn drop(&mut self) {
                assert!(self.2.upgrade().is_some(), "native window already dropped");
                self.1.lock().unwrap().push(self.0);
            }
        }
        let native_owner = Arc::new(());
        let events = Arc::new(Mutex::new(Vec::new()));
        let resource = |name| Resource(name, events.clone(), Arc::downgrade(&native_owner));
        let device = resource("device");
        let renderer = resource("renderer");
        let decoder = resource("decoder");
        let mut workers = Workers::default();
        let slot = Arc::new(video::FrameSlot::default());
        let present_slot = slot.clone();
        let (ready, started) = mpsc::channel();
        let mut threads = vec![
            thread::Builder::new()
                .name("present".into())
                .spawn(move || {
                    let _renderer = renderer;
                    ready.send(()).unwrap();
                    assert!(present_slot.wait(0).2);
                })
                .unwrap(),
        ];
        let queue = Arc::new(video::DecodeQueue::default());
        let (live_sender, input) = mpsc::channel();
        workers.decoder_input(queue.clone(), live_sender.clone());
        threads.push(thread::spawn(move || {
            let _decoder = decoder;
            // An idle decoder must wake without the device sender being dropped.
            assert!(queue.recv(&input).is_none());
        }));
        started.recv_timeout(Duration::from_secs(1)).unwrap();
        workers.finish(&slot, &mut threads, Duration::from_secs(1));
        workers.finish(&slot, &mut threads, Duration::ZERO); // repeat quit / Drop
        assert!(threads.is_empty());
        assert_eq!(*events.lock().unwrap(), ["renderer", "decoder"]);
        drop(device);
        assert_eq!(*events.lock().unwrap(), ["renderer", "decoder", "device"]);
        drop(native_owner);
    }

    fn delta() -> video::AccessUnit {
        video::AccessUnit {
            data: Vec::new(),
            rtp_ts: 0,
            key: false,
            params: false,
            corrupt: false,
            packets: 1,
            first_pkt_us: 0,
            last_pkt_us: 0,
        }
    }

    #[test]
    fn stop_discards_the_decoder_backlog() {
        use std::sync::Arc;
        let mut workers = Workers::default();
        let queue = Arc::new(video::DecodeQueue::default());
        let (tx, rx) = mpsc::channel();
        workers.decoder_input(queue.clone(), tx.clone());
        for _ in 0..100 {
            queue.send(&tx, delta());
        }
        // The decoder is mid-decode: stop must keep it from taking queued work.
        workers.finish(
            &video::FrameSlot::default(),
            &mut Vec::new(),
            Duration::from_secs(1),
        );
        assert!(queue.recv(&rx).is_none());
        assert_eq!(queue.pending(), 99);
    }

    #[test]
    fn decoder_thread_exits_on_stop_with_live_sender_and_backlog() {
        use std::sync::Arc;
        let mut workers = Workers::default();
        let queue = Arc::new(video::DecodeQueue::default());
        let (tx, rx) = mpsc::channel();
        workers.decoder_input(queue.clone(), tx.clone());
        let slot = Arc::new(video::FrameSlot::default());
        let mut threads = vec![
            video::spawn_decoder(
                Default::default(),
                Arc::default(),
                rx,
                queue.clone(),
                slot.clone(),
                || {},
                || 0,
            )
            .unwrap(),
        ];
        tx.send(video::DecoderInput::Reset).unwrap();
        for _ in 0..100 {
            queue.send(&tx, delta());
        }
        workers.finish(&slot, &mut threads, Duration::from_secs(1));
        assert!(threads.is_empty());
        // The joined thread dropped its receiver although tx is still alive.
        assert!(tx.send(video::DecoderInput::Reset).is_err());
    }

    #[test]
    fn join_waits_for_worker_destructors() {
        struct Destructor(mpsc::Sender<()>, mpsc::Receiver<()>);
        impl Drop for Destructor {
            fn drop(&mut self) {
                self.0.send(()).unwrap();
                self.1.recv().unwrap();
            }
        }
        let (dropping, in_drop) = mpsc::channel();
        let (release, allowed) = mpsc::channel();
        let worker = thread::spawn(move || {
            let _guard = Destructor(dropping, allowed);
        });
        let (joined, result) = mpsc::channel();
        let waiter = thread::spawn(move || {
            join_workers(&mut vec![worker], Duration::from_secs(2));
            joined.send(()).unwrap();
        });
        in_drop.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(
            result.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        release.send(()).unwrap();
        result.recv_timeout(Duration::from_secs(1)).unwrap();
        waiter.join().unwrap();
    }

    #[test]
    fn stalled_present_times_out_and_still_cancels_decoder_input() {
        use std::sync::Arc;
        let mut workers = Workers::default();
        let (release, stalled) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        let mut threads = vec![
            thread::Builder::new()
                .name("present".into())
                .spawn(move || {
                    stalled.recv().unwrap();
                    done.send(()).unwrap();
                })
                .unwrap(),
        ];
        let queue = Arc::new(video::DecodeQueue::default());
        let (tx, input) = mpsc::channel();
        workers.decoder_input(queue.clone(), tx.clone());
        let (decoded, decoder_done) = mpsc::channel();
        threads.push(thread::spawn(move || {
            while queue.recv(&input).is_some() {}
            decoded.send(()).unwrap();
        }));
        let start = std::time::Instant::now();
        workers.finish(
            &video::FrameSlot::default(),
            &mut threads,
            Duration::from_millis(10),
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        // The shared deadline is exhausted, but the decoder still observes
        // cancellation and exits, even with the original sender alive.
        decoder_done.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(tx);
        release.send(()).unwrap();
        completed.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(threads.is_empty());
    }

    #[test]
    fn panicked_worker_does_not_skip_remaining_joins() {
        let (tx, rx) = mpsc::channel();
        let mut threads = vec![
            thread::spawn(|| panic!("simulated worker failure")),
            thread::spawn(move || tx.send(()).unwrap()),
        ];
        join_workers(&mut threads, Duration::from_secs(1));
        assert!(threads.is_empty());
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
    }

    // Run the real handler in an isolated test process: dispositions are global,
    // and testing the emergency exit must never terminate the parent harness.
    #[test]
    fn signals_notify_channel_and_second_signal_forces_exit() {
        for first in SIGNALS {
            for second in [
                None,
                Some(libc::SIGINT),
                Some(libc::SIGTERM),
                Some(libc::SIGHUP),
            ] {
                let case = format!("{first},{}", second.unwrap_or(0));
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", HELPER, "--nocapture"])
                    .env(CHILD, &case)
                    .spawn()
                    .unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                let status = loop {
                    if let Some(status) = child.try_wait().unwrap() {
                        break status;
                    }
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("signal child timed out: {case}");
                    }
                    thread::sleep(Duration::from_millis(10));
                };
                assert_eq!(
                    status.code(),
                    Some(second.map_or(0, |s| 128 + s)),
                    "{case}: {status}"
                );
            }
        }
    }

    #[test]
    fn signal_child() {
        let Ok(case) = std::env::var(CHILD) else {
            return;
        };
        let (first, second) = case.split_once(',').unwrap();
        let first = first.parse::<i32>().unwrap();
        let second = second.parse::<i32>().unwrap();
        let (tx, rx) = mpsc::channel();
        install_with(move || tx.send(()).unwrap()).unwrap();
        assert_eq!(
            install_with(|| {}).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        // SAFETY: the bridge owns these signal dispositions in this child only.
        unsafe {
            *libc::__errno_location() = libc::EDOM;
            assert_eq!(libc::raise(first), 0);
            assert_eq!(*libc::__errno_location(), libc::EDOM);
        }
        assert!(
            requested(),
            "modal workers must see the first signal immediately"
        );
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(3)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        if second != 0 {
            // Simulate cleanup hanging after the notification, including a
            // different second signal and a watcher that has already returned.
            unsafe { libc::raise(second) };
            panic!("second signal returned instead of forcing exit");
        }
    }
}
