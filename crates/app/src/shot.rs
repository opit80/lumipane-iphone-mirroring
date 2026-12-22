//! Screenshots and their editor run off the mirror / presentation threads.

mod model;
mod paint;
mod window;

use std::{sync::{Arc, atomic::{AtomicBool, AtomicIsize, Ordering}}, thread::JoinHandle, time::{Duration, Instant}};
use anyhow::Result;
use input::geom::Rotation;
use windows::Win32::{Foundation::RECT, System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize}};
use crate::{record, winclip};
use paint::Image;

pub enum Capture { Phone(device::screenshot::Screenshot), Video(record::Nv12, Rotation) }

#[derive(Default)]
struct Session {
    stopping: AtomicBool,
    hwnd: AtomicIsize,
    files: record::ScreenshotFiles,
}

impl Session {
    fn stopping(&self) -> bool { self.stopping.load(Ordering::Acquire) }

    fn wake(&self) {
        use windows::Win32::{Foundation::{HWND, LPARAM, WPARAM}, UI::WindowsAndMessaging::PostMessageW};
        let hwnd = self.hwnd.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe { let _ = PostMessageW(Some(HWND(hwnd as _)), window::WM_SHUTDOWN, WPARAM(0), LPARAM(0)); }
        }
    }
}

struct Worker { thread: JoinHandle<()>, session: Arc<Session> }

/// Owned by the app, including workers still preparing their first image.
#[derive(Default)]
pub struct Editors { workers: Vec<Worker>, stopping: bool }

impl Editors {
    pub fn start(&mut self, capture: Capture, owner: isize, scale: f64, work: RECT,
        done: impl Fn(Result<String, String>) + Send + 'static) -> Result<()> {
        anyhow::ensure!(!self.stopping, "screenshot editors stopped");
        self.reap();
        let session = Arc::new(Session::default());
        let worker = session.clone();
        let thread = start(capture, owner, scale, work, worker, done)?;
        self.workers.push(Worker { thread, session });
        Ok(())
    }

    fn reap(&mut self) {
        let mut i = 0;
        while i < self.workers.len() {
            if self.workers[i].thread.is_finished() {
                let _ = self.workers.swap_remove(i).thread.join();
            } else { i += 1; }
        }
    }

    pub fn shutdown(&mut self) { self.stop(Duration::from_secs(3)); }

    fn stop(&mut self, timeout: Duration) {
        self.stopping = true;
        let deadline = Instant::now() + timeout;
        for worker in &self.workers { worker.session.stopping.store(true, Ordering::Release); }
        let count = self.workers.len();
        loop {
            self.reap();
            if self.workers.is_empty() || Instant::now() >= deadline { break; }
            // Repeat for a window or native save dialog created during shutdown.
            for worker in &self.workers { worker.session.wake(); }
            // Clipboard ownership changes can synchronously message this thread.
            // Dispatch sent messages without consuming the app's queued events.
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW, WM_NULL};
                let _ = PeekMessageW(&mut MSG::default(), None, WM_NULL, WM_NULL, PM_NOREMOVE);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let timed_out = self.workers.len();
        for worker in self.workers.drain(..) {
            worker.session.files.cancel();
            worker.session.wake();
        }
        if count != 0 { tracing::info!(editors = count, timed_out, "screenshot editors stopped"); }
    }
}

impl Drop for Editors {
    fn drop(&mut self) { self.shutdown(); }
}

fn start(capture: Capture, owner: isize, scale: f64, work: RECT, session: Arc<Session>,
    done: impl Fn(Result<String, String>) + Send + 'static) -> Result<JoinHandle<()>> {
    std::thread::Builder::new().name("screenshot-editor".into()).spawn(move || {
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok();
        if let Err(e) = result { done(Err(format!("screenshot COM: {e}"))); return; }
        let result = prepare(capture);
        match result {
            Err(e) => done(Err(format!("screenshot: {e:#}"))),
            Ok(_) if session.files.cancelled() => {},
            Ok((image, png)) => {
                let copied = winclip::write_screenshot(owner, &png, image.width, image.height, &image.bgra).is_some();
                let path = session.files.save(&png);
                tracing::info!(copied, saved = path.is_ok(), width = image.width, height = image.height, "screenshot ready; clipboard bridge suppressed");
                if let Err(e) = &path { tracing::warn!("screenshot save: {e:#}"); }
                let text = match (path.is_ok(), copied) {
                    (true, true) => "Screenshot copied and saved to Pictures › Lumipane",
                    (true, false) => "Screenshot saved. Couldn't copy to clipboard",
                    (false, true) => "Screenshot copied. Couldn't save to Pictures › Lumipane",
                    (false, false) => "Couldn't copy or save screenshot",
                };
                done(Ok(text.into()));
                if !session.stopping() && std::env::var_os("MIRROR_SHOT_EDITOR").is_none_or(|v| v != "0")
                    && let Err(e) = window::run(image, path.ok(), scale as f32, work, text.into(), session.clone())
                {
                    tracing::warn!("screenshot editor: {e:#}");
                    done(Ok(format!("{text}. Editor unavailable")));
                }
            },
        }
        unsafe { CoUninitialize(); }
    })
    .map_err(Into::into)
}

fn prepare(capture: Capture) -> Result<(Image, Vec<u8>)> {
    match capture {
        Capture::Phone(shot) => {
            tracing::info!(width = shot.width, height = shot.height, "screenshot source=phone");
            Ok((Image::decode(&shot.png)?, shot.png))
        },
        Capture::Video(picture, rotation) => {
            let (rgb, width, height) = record::to_rgb(&picture, rotation);
            let mut bgra = Vec::with_capacity(width as usize * height as usize * 4);
            for p in rgb.as_chunks::<3>().0 { bgra.extend_from_slice(&[p[2], p[1], p[0], 255]); }
            let image = Image { width, height, bgra };
            let png = image.png()?;
            tracing::info!(width, height, "screenshot source=video fallback");
            Ok((image, png))
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn shutdown_joins_active_export_and_rejects_new_captures() {
        let session = Arc::new(Session::default());
        let worker = session.clone();
        let (done, completed) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            while !worker.stopping() { std::thread::yield_now(); }
            assert!(!worker.files.cancelled(), "the active export has its grace period");
            done.send(()).unwrap();
        });
        let mut editors = Editors { workers: vec![Worker { thread, session }], stopping: false };
        editors.stop(Duration::from_secs(1));
        completed.try_recv().unwrap();
        assert!(editors.workers.is_empty());
        let capture = Capture::Video(record::Nv12 { data: vec![], width: 0, height: 0 }, Rotation::R0);
        assert!(editors.start(capture, 0, 1.0, RECT::default(), |_| panic!("must not start")).is_err());
        editors.shutdown();
    }

    #[test]
    fn shutdown_deadline_cancels_a_worker_without_waiting_forever() {
        let session = Arc::new(Session::default());
        let worker = session.clone();
        let (release, wait) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            wait.recv().unwrap();
            assert!(worker.stopping());
            assert!(worker.files.cancelled());
            done.send(()).unwrap();
        });
        let mut editors = Editors { workers: vec![Worker { thread, session }], stopping: false };
        let start = Instant::now();
        editors.stop(Duration::from_millis(20));
        assert!(start.elapsed() < Duration::from_secs(1));
        release.send(()).unwrap();
        completed.recv_timeout(Duration::from_secs(1)).unwrap();
    }
}
