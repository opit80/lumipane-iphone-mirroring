//! Present-return -> next X11 vblank is an estimate, not frame completion.
//! wgpu-hal 30 supports VK_GOOGLE_display_timing but the shared device does not
//! request its feature. KHR_present_wait/present_id are not wired up by wgpu.
//! Do not infer Vulkan frame IDs from other clients' X11 Pixmap serials.
use crate::{
    metrics::{DisplaySample, FrameRecord, Metrics},
    render::Renderer,
};
use std::{
    collections::VecDeque,
    io::{PipeReader, PipeWriter, Read, Write},
    os::fd::{AsRawFd, RawFd},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering::{AcqRel, Relaxed, Release}},
        mpsc,
    },
    time::Duration,
};

#[path = "x11.rs"]
mod x11;


const MAX_PENDING: usize = 64;
const TIMEOUT_US: u64 = 100_000;

struct Pending {
    serial: u32,
    record: FrameRecord,
    tap: Option<u64>,
    period: u64,
    target_msc: Option<u64>,
}

struct Resolved {
    pending: Pending,
    shown: u64,
    source: Source,
    #[cfg(test)]
    msc_ust: Option<(u64, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Source {
    Refresh,
    Ust,
    Arrival,
}

impl Source {
    fn load(source: &AtomicU8) -> Self {
        match source.load(Relaxed) {
            1 => Self::Ust,
            2 => Self::Arrival,
            _ => Self::Refresh,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Ust => "X11 vblank UST (not Vulkan frame feedback)",
            Self::Arrival => "X11 MSC notification receipt (includes delivery delay)",
            Self::Refresh => "one refresh after Present (phase unknown)",
        }
    }
}

struct Vblank {
    shown: u64,
    source: Source,
}

/// Wakes the worker's poll(2); one pending byte bounds the pipe writes.
struct Wake {
    pending: Arc<AtomicBool>,
    writer: PipeWriter,
}

impl Wake {
    fn notify(&mut self) {
        if !self.pending.swap(true, AcqRel) {
            let _ = self.writer.write_all(&[1]);
        }
    }
}

pub(super) struct Timing {
    tx: Option<mpsc::SyncSender<Pending>>,
    wake: Option<Wake>,
    worker: Option<std::thread::JoinHandle<()>>,
    rx: mpsc::Receiver<Resolved>,
    ready: Vec<Resolved>,
    source: Arc<AtomicU8>,
    serial: u32,
    qpc_to_us: fn(i64) -> u64,
    last_shown: u64,
}

impl Timing {
    pub fn new(r: &Renderer, now_us: fn() -> u64, qpc_to_us: fn(i64) -> u64) -> Self {
        // Present UST uses CLOCK_MONOTONIC microseconds on Linux, as does wgpu's
        // Vulkan Adapter::get_presentation_timestamp (which returns nanoseconds).
        let timestamp = r.context.adapter.get_presentation_timestamp();
        // Read the app clock after wgpu's call, as its API requires: internal
        // locks can delay the timestamp read, invalidating a midpoint estimate.
        let app_us = now_us();
        let offset_us =
            (!timestamp.is_invalid()).then(|| i128::from(app_us) - (timestamp.0 / 1_000) as i128);
        let (tx, input) = mpsc::sync_channel(MAX_PENDING);
        let (output, rx) = mpsc::sync_channel(MAX_PENDING);
        let source = Arc::new(AtomicU8::new(Source::Refresh as u8));
        let worker_source = source.clone();
        let window = r.swapchain.hwnd as u32;
        // Keep X roundtrips and notification scheduling off the present thread,
        // including while the phone is idle or a frame is being rendered.
        let worker = std::io::pipe().and_then(|(mut reader, writer)| {
            let pending = Arc::new(AtomicBool::new(false));
            let worker_pending = pending.clone();
            std::thread::Builder::new().name("scanout-estimate".into()).spawn(move || {
                let present = x11::Present::new(window).map_err(|e| {
                    tracing::warn!("scanout estimate: X11 Present unavailable ({e:#}); using one refresh, phase unknown");
                }).ok();
                let mut worker = Worker {
                    present,
                    pending: VecDeque::new(), offset_us, source: worker_source,
                    fallback_logged: false, arrival_logged: false,
                };
                tracing::info!("scanout ESTIMATE: {}; immediate flips unknown",
                    if worker.present.is_some() { "waiting for X11 next-vblank; no Vulkan frame feedback" }
                    else { "one refresh after Present; phase unknown" });
                loop {
                    loop {
                        match input.try_recv() {
                            Ok(pending) => worker.submitted(pending),
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => return,
                        }
                    }
                    // Sleep until a frame, an X event or the oldest sample's timeout.
                    let timeout = if worker.poll(now_us, &output) { worker.timeout_ms(now_us()) } else { 0 };
                    let x11 = worker.present.as_ref().map(x11::Present::fd);
                    match wait(x11, &mut reader, &worker_pending, timeout) {
                        Ok(Woke::Ready) => {}
                        Ok(Woke::X11Closed) => worker.disable(anyhow::anyhow!("connection closed")),
                        Ok(Woke::Closed) => return,
                        Err(e) => {
                            tracing::warn!("scanout estimate: wait failed ({e}); using one refresh, phase unknown");
                            return;
                        }
                    }
                }
            }).map(|worker| (worker, Wake { pending, writer }))
        });
        let (tx, wake, worker) = match worker {
            Ok((worker, wake)) => (Some(tx), Some(wake), Some(worker)),
            Err(e) => {
                tracing::warn!(
                    "scanout estimate worker unavailable ({e}); using one refresh, phase unknown"
                );
                (None, None, None)
            }
        };
        if r.context
            .adapter
            .features()
            .contains(wgpu::Features::VULKAN_GOOGLE_DISPLAY_TIMING)
        {
            tracing::info!(
                "adapter supports VK_GOOGLE_display_timing; frame timing needs the GPU feature + ash integration"
            );
        }
        Self {
            tx,
            wake,
            worker,
            rx,
            ready: Vec::new(),
            source,
            serial: 0,
            qpc_to_us,
            last_shown: 0,
        }
    }

    pub fn label(&self) -> &'static str {
        match Source::load(&self.source) {
            Source::Ust => "scanout ESTIMATE: X11 vblank UST (not Vulkan frame feedback)",
            Source::Arrival => "scanout ESTIMATE: X11 MSC receipt (includes delivery delay)",
            Source::Refresh => "scanout ESTIMATE: one refresh after Present (phase unknown)",
        }
    }

    pub fn submitted(&mut self, record: FrameRecord, tap: Option<u64>, r: &Renderer) {
        self.serial = self.serial.wrapping_add(1).max(1);
        let pending = Pending {
            serial: self.serial,
            record,
            tap,
            period: refresh_period(r),
            target_msc: None,
        };
        if let Some(tx) = &self.tx {
            match tx.try_send(pending) {
                Ok(()) => {
                    if let Some(wake) = &mut self.wake {
                        wake.notify();
                    }
                }
                Err(mpsc::TrySendError::Full(_)) => {
                    tracing::debug!(
                        seq = record.seq,
                        "scanout estimate queue full; sample dropped"
                    );
                }
                Err(mpsc::TrySendError::Disconnected(pending)) => {
                    self.tx = None;
                    self.source.store(Source::Refresh as u8, Relaxed);
                    self.ready.push(resolve(pending, None));
                }
            }
        } else {
            self.ready.push(resolve(pending, None));
        }
    }

    pub fn poll(&mut self, now: u64, metrics: &mut Metrics) {
        self.ready.extend(self.rx.try_iter());
        self.ready.sort_unstable_by_key(|r| r.shown);
        let mut deferred = Vec::new();
        for resolved in self.ready.drain(..) {
            let Resolved {
                pending,
                shown,
                source,
                #[cfg(test)]
                msc_ust,
            } = resolved;
            if shown > now {
                // A coarse estimate must not publish a future audio/video clock.
                if deferred.len() < MAX_PENDING {
                    deferred.push(Resolved {
                        pending,
                        shown,
                        source,
                        #[cfg(test)]
                        msc_ust,
                    });
                }
                continue;
            }
            if shown < self.last_shown {
                continue; // Late feedback must not move shared audio/video time back.
            }
            self.last_shown = shown;
            let shown = (self.qpc_to_us)(shown.min(i64::MAX as u64) as i64);
            metrics.push_display(sample(pending.record, shown));
            if let Some(down) = pending.tap
                && let Some(tap) = metrics.tap_shown(down, shown)
            {
                tracing::info!(
                    "tap -> scanout estimate {:.1} ms ({})",
                    tap.to_screen_us.unwrap_or_default() as f64 / 1_000.0,
                    source.label()
                );
            }
        }
        self.ready = deferred;
    }
}

impl Drop for Timing {
    fn drop(&mut self) {
        // Disconnect first, then close the pipe that wakes the worker's poll(2).
        // Keep the owner window alive until its Present connection has stopped.
        self.tx.take();
        self.wake.take();
        if let Some(worker) = self.worker.take() {
            crate::shutdown::join_workers(&mut vec![worker], Duration::from_millis(250));
        }
    }
}

struct Worker {
    present: Option<x11::Present>,
    pending: VecDeque<Pending>,
    offset_us: Option<i128>,
    source: Arc<AtomicU8>,
    fallback_logged: bool,
    arrival_logged: bool,
}

impl Worker {
    fn submitted(&mut self, pending: Pending) {
        if self.pending.len() == MAX_PENDING {
            let old = self.pending.pop_front().unwrap();
            tracing::debug!(
                seq = old.record.seq,
                "scanout estimate pending limit reached; sample dropped"
            );
        }
        if let Some(present) = &self.present
            && let Err(e) = present.notify(pending.serial, 0)
        {
            self.disable(e);
        }
        self.pending.push_back(pending);
    }

    /// False if events may still be buffered in the X connection, which
    /// poll(2) on its socket would not report.
    fn poll(&mut self, now_us: impl Fn() -> u64, output: &mpsc::SyncSender<Resolved>) -> bool {
        let mut drained = false;
        for _ in 0..MAX_PENDING * 2 {
            let event = match self.present.as_ref().map(x11::Present::poll) {
                Some(Ok(Some(event))) => event,
                Some(Err(e)) => {
                    self.disable(e);
                    drained = true;
                    break;
                }
                _ => {
                    drained = true;
                    break;
                }
            };
            // Receipt time is on the app's monotonic clock. Read it after poll,
            // not at the start of the batch: X11 and scheduling may delay us.
            let now = now_us();
            let Some(index) = self.pending.iter().position(|p| p.serial == event.serial) else {
                continue;
            };
            match feedback(&self.pending[index], &event, self.offset_us, now) {
                Feedback::Next(target) => {
                    self.pending[index].target_msc = Some(target);
                    if let Err(e) = self.present.as_ref().unwrap().notify(event.serial, target) {
                        self.disable(e);
                    }
                }
                Feedback::Done(shown) => {
                    let pending = self.pending.remove(index).unwrap();
                    let resolved = resolve(pending, shown);
                    #[cfg(test)]
                    let resolved = Resolved {
                        msc_ust: Some((event.msc, event.ust)),
                        ..resolved
                    };
                    self.publish(resolved, output);
                }
            }
        }
        self.drain_expired(now_us(), self.present.is_none(), output);
        drained
    }

    /// Until the oldest sample falls back to one refresh; -1 waits for news.
    fn timeout_ms(&self, now: u64) -> i32 {
        self.pending.front().map_or(-1, |p| {
            let left = p.record.presented.saturating_add(TIMEOUT_US).saturating_sub(now);
            left.div_ceil(1_000).min(i32::MAX as u64) as i32
        })
    }

    fn drain_expired(&mut self, now: u64, unavailable: bool, output: &mpsc::SyncSender<Resolved>) {
        while self
            .pending
            .front()
            .is_some_and(|p| unavailable || now.saturating_sub(p.record.presented) >= TIMEOUT_US)
        {
            let pending = self.pending.pop_front().unwrap();
            self.publish(resolve(pending, None), output);
        }
    }

    fn publish(&mut self, resolved: Resolved, output: &mpsc::SyncSender<Resolved>) {
        self.source.store(resolved.source as u8, Relaxed);
        match resolved.source {
            Source::Arrival if !self.arrival_logged => {
                self.arrival_logged = true;
                tracing::info!(
                    "scanout estimate: missing/invalid UST or clock mapping; using MSC notification receipt time, includes delivery/scheduling delay"
                );
            }
            Source::Refresh if self.present.is_some() && !self.fallback_logged => {
                self.fallback_logged = true;
                tracing::info!(
                    "scanout estimate: unusable X11 vblank or 100 ms notification timeout (display may be off); using one refresh, phase unknown; will keep checking X11"
                );
            }
            _ => {}
        }
        let _ = output.try_send(resolved);
    }

    fn disable(&mut self, e: anyhow::Error) {
        self.present = None;
        self.source.store(Source::Refresh as u8, Relaxed);
        tracing::warn!(
            "scanout estimate: X11 Present failed ({e:#}); using one refresh, phase unknown"
        );
    }
}

#[derive(Debug, PartialEq)]
enum Woke {
    Ready,
    X11Closed,
    /// The present thread dropped `Timing`.
    Closed,
}

fn wait(x11: Option<RawFd>, reader: &mut PipeReader, pending: &AtomicBool, timeout_ms: i32) -> std::io::Result<Woke> {
    let mut fds = [
        libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        // poll ignores negative descriptors.
        libc::pollfd { fd: x11.unwrap_or(-1), events: libc::POLLIN, revents: 0 },
    ];
    loop {
        // SAFETY: both pollfd entries are initialized and outlive the call;
        // poll only writes their revents fields.
        let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if result >= 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
        let mut byte = [0];
        if reader.read(&mut byte)? == 0 {
            return Ok(Woke::Closed);
        }
        pending.store(false, Release);
    }
    if fds[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        return Ok(Woke::X11Closed);
    }
    Ok(Woke::Ready)
}

enum Feedback {
    Next(u64),
    Done(Option<Vblank>),
}

fn feedback(p: &Pending, event: &x11::Complete, offset: Option<i128>, now: u64) -> Feedback {
    if p.target_msc.is_some_and(|target| event.msc < target) {
        return Feedback::Done(None);
    }
    if let Some(shown) = offset.and_then(|offset| app_time(event.ust, offset))
        && event.ust != 0
        && shown >= p.record.presented
        && shown <= now.saturating_add(1_000)
        && shown - p.record.presented <= TIMEOUT_US
    {
        return Feedback::Done(Some(Vblank {
            shown,
            source: Source::Ust,
        }));
    }
    // A target=0 reply can describe a vblank before Present. Without a usable
    // UST, require a subsequent MSC before timestamping notification receipt.
    if p.target_msc.is_none() {
        return event
            .msc
            .checked_add(1)
            .map_or(Feedback::Done(None), Feedback::Next);
    }
    // Neither MSC nor receipt time identifies a Vulkan frame or a tearing flip.
    Feedback::Done(
        (now >= p.record.presented && now - p.record.presented <= TIMEOUT_US).then_some(Vblank {
            shown: now,
            source: Source::Arrival,
        }),
    )
}

fn resolve(pending: Pending, vblank: Option<Vblank>) -> Resolved {
    let Vblank { shown, source } = vblank.unwrap_or_else(|| Vblank {
        shown: pending.record.presented.saturating_add(pending.period),
        source: Source::Refresh,
    });
    Resolved {
        shown,
        source,
        pending,
        #[cfg(test)]
        msc_ust: None,
    }
}

fn refresh_period(r: &Renderer) -> u64 {
    let millihertz = r
        .swapchain
        .window
        .current_monitor()
        .and_then(|m| m.refresh_rate_millihertz())
        .unwrap_or(60_000)
        .max(1);
    1_000_000_000u64.div_ceil(u64::from(millihertz))
}

fn app_time(ust: u64, offset: i128) -> Option<u64> {
    u64::try_from(i128::from(ust) + offset).ok()
}

fn sample(record: FrameRecord, shown: u64) -> DisplaySample {
    let shown = shown.max(record.presented);
    DisplaySample {
        at_us: shown,
        present_to_vblank_us: shown - record.presented,
        rx_to_vblank_us: shown.saturating_sub(record.rx_last),
        immediate: false, // NotifyMSC cannot establish whether this frame tore.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> FrameRecord {
        FrameRecord {
            seq: 1,
            rx_first: 1_000,
            rx_last: 1_100,
            dec_start: 1_200,
            dec_end: 1_300,
            wake: 1_400,
            ready: 1_500,
            presented: 2_000,
            bytes: 1_000,
            key: false,
        }
    }

    #[test]
    fn ust_uses_app_epoch_without_unsigned_underflow() {
        assert_eq!(app_time(12_000_000, -11_999_000), Some(1_000));
        assert_eq!(app_time(11_000_000, -11_999_000), None);
        assert_eq!(app_time(u64::MAX, 1), None);
    }

    #[test]
    fn display_stages_and_tap_use_the_same_clock() {
        let mut metrics = Metrics::default();
        metrics.push(record());
        metrics.push_tap(crate::metrics::TapResult {
            down_us: 100,
            to_wire_us: 900,
            to_present_us: 1_900,
            to_screen_us: None,
        });
        let display = sample(record(), 5_000);
        assert_eq!(display.at_us, 5_000);
        assert_eq!(display.present_to_vblank_us, 3_000);
        assert_eq!(display.rx_to_vblank_us, 3_900);
        assert!(!display.immediate);
        metrics.push_display(display);
        assert_eq!(metrics.display_stats(), ((3.0, 3.0), (3.9, 3.9), 1));
        assert_eq!(
            metrics.tap_shown(100, 5_000).unwrap().to_screen_us,
            Some(4_900)
        );
        assert_eq!(sample(record(), 1_000).present_to_vblank_us, 0);
    }

    #[test]
    fn feedback_targets_next_vblank_and_rejects_bad_clocks_and_msc() {
        let mut p = Pending {
            serial: 1,
            record: record(),
            tap: None,
            period: 6_945,
            target_msc: None,
        };
        let mut event = x11::Complete {
            serial: 1,
            ust: 11_999_000,
            msc: 50,
        };
        assert!(matches!(
            feedback(&p, &event, Some(-11_999_000), 2_500),
            Feedback::Next(51)
        ));
        p.target_msc = Some(51);
        event.ust = 12_004_000; // app time 5,000 us
        event.msc = 51;
        assert!(matches!(
            feedback(&p, &event, Some(-11_999_000), 5_100),
            Feedback::Done(Some(Vblank {
                shown: 5_000,
                source: Source::Ust
            }))
        ));
        event.msc = 50;
        assert!(matches!(
            feedback(&p, &event, Some(-11_999_000), 5_100),
            Feedback::Done(None)
        ));
        event.msc = 51;
        event.ust = 20_000_000; // unrelated clock domain / future UST
        assert!(matches!(
            feedback(&p, &event, Some(-11_999_000), 5_100),
            Feedback::Done(Some(Vblank {
                shown: 5_100,
                source: Source::Arrival
            }))
        ));
        assert_eq!(resolve(p, None).shown, 8_945);
    }

    #[test]
    fn zero_ust_requires_advancing_msc_then_uses_monotonic_receipt_time() {
        let mut p = Pending {
            serial: 1,
            record: record(),
            tap: None,
            period: 10_000,
            target_msc: None,
        };
        let mut event = x11::Complete {
            serial: 1,
            ust: 0,
            msc: 50,
        };
        assert!(matches!(
            feedback(&p, &event, Some(-11_999_000), 3_000),
            Feedback::Next(51)
        ));
        p.target_msc = Some(51);
        assert!(matches!(
            feedback(&p, &event, None, 4_000),
            Feedback::Done(None)
        ));
        event.msc = 51;
        for offset in [None, Some(-11_999_000)] {
            assert!(matches!(
                feedback(&p, &event, offset, 5_000),
                Feedback::Done(Some(Vblank {
                    shown: 5_000,
                    source: Source::Arrival
                }))
            ));
            assert!(matches!(
                feedback(&p, &event, offset, 102_001),
                Feedback::Done(None)
            ));
        }
        // Valid UST without a GPU clock mapping also needs the receipt clock.
        event.ust = 12_004_000;
        assert!(matches!(
            feedback(&p, &event, None, 5_100),
            Feedback::Done(Some(Vblank {
                shown: 5_100,
                source: Source::Arrival
            }))
        ));
    }

    #[test]
    fn unavailable_present_bounds_and_drains_pending_samples() {
        let mut worker = Worker {
            present: None,
            pending: VecDeque::new(),
            offset_us: None,
            source: Arc::new(AtomicU8::new(Source::Refresh as u8)),
            fallback_logged: false,
            arrival_logged: false,
        };
        for serial in 1..=100 {
            worker.submitted(Pending {
                serial,
                record: record(),
                tap: Some(100),
                period: 10_000,
                target_msc: None,
            });
        }
        assert_eq!(worker.pending.len(), MAX_PENDING);
        let (tx, rx) = mpsc::sync_channel(MAX_PENDING);
        worker.poll(|| 200_000, &tx);
        assert!(worker.pending.is_empty());
        let results: Vec<_> = rx.try_iter().collect();
        assert_eq!(results.len(), MAX_PENDING);
        assert!(
            results
                .iter()
                .all(|r| r.source == Source::Refresh && r.shown == 12_000)
        );
    }

    #[test]
    fn worker_sleeps_until_the_oldest_timeout_or_a_wake() {
        let mut worker = Worker {
            present: None,
            pending: VecDeque::new(),
            offset_us: None,
            source: Arc::new(AtomicU8::new(Source::Refresh as u8)),
            fallback_logged: false,
            arrival_logged: false,
        };
        assert_eq!(worker.timeout_ms(0), -1);
        for presented in [2_000, 3_000] {
            worker.pending.push_back(Pending {
                serial: 1,
                record: FrameRecord { presented, ..record() },
                tap: None,
                period: 10_000,
                target_msc: None,
            });
        }
        assert_eq!(worker.timeout_ms(2_000), 100);
        assert_eq!(worker.timeout_ms(50_500), 52);
        assert_eq!(worker.timeout_ms(102_000), 0);
        assert_eq!(worker.timeout_ms(500_000), 0);

        let (mut reader, writer) = std::io::pipe().unwrap();
        let pending = Arc::new(AtomicBool::new(false));
        let mut wake = Wake { pending: pending.clone(), writer };
        assert_eq!(wait(None, &mut reader, &pending, 0).unwrap(), Woke::Ready);
        wake.notify();
        wake.notify();
        assert!(pending.load(Relaxed));
        assert_eq!(wait(None, &mut reader, &pending, -1).unwrap(), Woke::Ready);
        assert!(!pending.load(Relaxed));
        drop(wake);
        assert_eq!(wait(None, &mut reader, &pending, -1).unwrap(), Woke::Closed);
    }

    #[test]
    fn missing_notifications_time_out_and_later_feedback_recovers() {
        let source = Arc::new(AtomicU8::new(Source::Ust as u8));
        let mut worker = Worker {
            present: None,
            pending: VecDeque::new(),
            offset_us: None,
            source: source.clone(),
            fallback_logged: false,
            arrival_logged: false,
        };
        let (tx, rx) = mpsc::sync_channel(MAX_PENDING);
        for serial in 1..=2 {
            worker.submitted(Pending {
                serial,
                record: record(),
                tap: None,
                period: 10_000,
                target_msc: None,
            });
        }
        // Model an active connection which delivers no events (e.g. DPMS).
        worker.drain_expired(101_999, false, &tx);
        assert_eq!(worker.pending.len(), 2);
        assert!(rx.try_recv().is_err());
        worker.drain_expired(102_000, false, &tx);
        assert!(worker.pending.is_empty());
        let results: Vec<_> = rx.try_iter().collect();
        assert_eq!(results.len(), 2);
        assert!(
            results
                .iter()
                .all(|r| r.shown == 12_000 && r.source == Source::Refresh)
        );
        assert_eq!(Source::load(&source), Source::Refresh);
        let pending = Pending {
            serial: 3,
            record: FrameRecord {
                presented: 104_000,
                ..record()
            },
            tap: None,
            period: 10_000,
            target_msc: Some(51),
        };
        worker.publish(
            resolve(
                pending,
                Some(Vblank {
                    shown: 115_000,
                    source: Source::Arrival,
                }),
            ),
            &tx,
        );
        assert_eq!(Source::load(&source), Source::Arrival);
        assert!(worker.arrival_logged);
        assert_eq!(rx.try_recv().unwrap().shown, 115_000);
    }

    #[test]
    #[ignore = "requires Vulkan and real X11/XWayland Present; inactive displays verify fallback and skip vblank assertions"]
    fn x11_vblank_matches_vulkan_clock_and_updates_metrics() -> anyhow::Result<()> {
        use anyhow::{Context, ensure};
        use std::time::Instant;
        use x11rb::{
            connection::Connection,
            protocol::xproto::{ConnectionExt, CreateWindowAux, WindowClass},
        };

        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
        let timestamp = adapter.get_presentation_timestamp();
        let app_us = crate::now_us();
        let offset_us =
            (!timestamp.is_invalid()).then(|| i128::from(app_us) - (timestamp.0 / 1_000) as i128);
        let (owner, screen) = x11rb::connect(None)?;
        let root = &owner.setup().roots[screen];
        let window = owner.generate_id()?;
        owner
            .create_window(
                root.root_depth,
                window,
                root.root,
                0,
                0,
                64,
                64,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new(),
            )?
            .check()?;
        owner.map_window(window)?.check()?;
        let source = Arc::new(AtomicU8::new(Source::Refresh as u8));
        let mut worker = Worker {
            present: Some(x11::Present::new(window)?),
            pending: VecDeque::new(),
            offset_us,
            source: source.clone(),
            fallback_logged: false,
            arrival_logged: false,
        };
        let presented = crate::now_us();
        let record = FrameRecord {
            presented,
            rx_first: presented,
            rx_last: presented,
            dec_start: presented,
            dec_end: presented,
            wake: presented,
            ready: presented,
            ..record()
        };
        worker.submitted(Pending {
            serial: 1,
            record,
            tap: Some(presented),
            period: 16_667,
            target_msc: None,
        });
        let (tx, rx) = mpsc::sync_channel(MAX_PENDING);
        let (mut reader, _writer) = std::io::pipe()?;
        let woken = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_secs(3);
        let resolved = loop {
            let drained = worker.poll(crate::now_us, &tx);
            if let Ok(resolved) = rx.try_recv() {
                break resolved;
            }
            ensure!(
                Instant::now() < deadline,
                "no resolved vblank within three seconds"
            );
            // As the worker thread does: sleep on the X socket until news or the timeout.
            let timeout = if drained { worker.timeout_ms(crate::now_us()) } else { 0 };
            let x11 = worker.present.as_ref().map(x11::Present::fd);
            ensure!(wait(x11, &mut reader, &woken, timeout)? != Woke::Closed, "wake pipe closed");
        };
        match resolved.source {
            Source::Refresh => {
                ensure!(
                    resolved.shown == presented + 16_667,
                    "incorrect refresh fallback"
                );
                ensure!(
                    worker.fallback_logged,
                    "missing notification fallback was not logged"
                );
                eprintln!(
                    "SKIP: no usable X11 vblank within 100 ms (display may be off); refresh fallback verified"
                );
            }
            Source::Arrival => {
                ensure!(worker.arrival_logged, "UST fallback was not logged");
                eprintln!("UST unavailable/invalid: advancing MSC receipt fallback verified");
            }
            Source::Ust => {
                ensure!(offset_us.is_some(), "UST was used without a clock mapping");
                eprintln!("X11 UST matches Vulkan/app monotonic clock");
            }
        }
        ensure!(
            resolved.shown >= presented,
            "vblank precedes Present return"
        );
        let shown = resolved.shown;
        let mut timing = Timing {
            tx: None,
            wake: None,
            worker: None,
            rx,
            ready: vec![resolved],
            source,
            serial: 1,
            qpc_to_us: crate::qpc_to_us,
            last_shown: 0,
        };
        let mut metrics = Metrics::default();
        metrics.push(record);
        metrics.push_tap(crate::metrics::TapResult {
            down_us: presented,
            to_wire_us: 0,
            to_present_us: 0,
            to_screen_us: None,
        });
        timing.poll(crate::now_us(), &mut metrics);
        ensure!(
            metrics.display_stats().2 == 1,
            "display sample was not published on the app clock"
        );
        let tap = metrics.taps.back().context("missing tap")?;
        ensure!(
            tap.to_screen_us == Some(shown - presented),
            "tap uses a different clock"
        );
        eprintln!(
            "{}: Present -> vblank {} us; {:?}",
            timing.label(),
            shown - presented,
            metrics.display_stats()
        );
        owner.destroy_window(window)?.check()?;
        Ok(())
    }
}
