#![cfg(target_os = "linux")]
//! Opt-in, real-binary tests. Run on an otherwise idle X11/XWayland desktop:
//! cargo test --offline -p app --test linux_smoke -- --ignored --nocapture --test-threads=1
//! Content also needs the app unit-test executable (built by `cargo test -p app
//! --no-run`), or MIRROR_SMOKE_PREVIEW_DIR containing freshly generated
//! linux::preview_tests PNGs. No phone, real settings or pairing records are used.

#[path = "linux_smoke/mod.rs"]
mod support;

use anyhow::{Result, ensure};
use std::{thread, time::Duration};
use support::{Session, smoke};

#[test]
#[ignore = "real X11 desktop"]
fn startup_window_identity_geometry() {
    smoke(|session| session.check_geometry());
}

#[test]
#[ignore = "real X11 desktop"]
fn welcome_pixels_match_cpu_preview() {
    smoke(|session| session.check_content());
}

#[test]
#[ignore = "real X11 desktop"]
fn ctrl_f10_toggles_information_panel() {
    smoke(|session| session.check_panel());
}

#[test]
#[ignore = "real X11 desktop"]
fn wm_delete_window_exits_cleanly() {
    smoke(Session::close);
}

#[test]
#[ignore = "real X11 desktop"]
fn sigterm_exits_cleanly() {
    smoke(|session| {
        session.terminate()?;
        session.check_exit()
    });
}

#[test]
#[ignore = "real X11 desktop"]
fn second_instance_exits_without_new_window() {
    smoke(|session| session.check_second_instance());
}

#[test]
#[ignore = "real X11 desktop"]
fn idle_cpu_and_rss_are_bounded() {
    smoke(|session| {
        // Exclude Vulkan/font/audio startup. All thresholds are provisional
        // acceptance budgets until the orchestrator reports real KDE/NVIDIA data.
        session.pause_alive(Duration::from_secs(3))?;
        let ticks_per_second = support::getconf("CLK_TCK")? as f64;
        let before = session.usage()?;
        let started = std::time::Instant::now();
        let mut peak_rss = before.rss_bytes;
        while started.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(250));
            peak_rss = peak_rss.max(session.usage()?.rss_bytes);
        }
        let after = session.usage()?;
        let cpu = (after.cpu_ticks - before.cpu_ticks) as f64
            / ticks_per_second
            / started.elapsed().as_secs_f64()
            * 100.0;
        let growth = peak_rss.saturating_sub(before.rss_bytes);
        eprintln!(
            "idle: {:.3}s, CPU={cpu:.2}% of ONE core, RSS start/peak/end={:.1}/{:.1}/{:.1} MiB, growth={:.1} MiB",
            started.elapsed().as_secs_f64(),
            before.rss_bytes as f64 / 1048576.0,
            peak_rss as f64 / 1048576.0,
            after.rss_bytes as f64 / 1048576.0,
            growth as f64 / 1048576.0,
        );
        // 5% means <0.75 CPU seconds over 15 seconds, independently of the
        // machine's core count. 512 MiB allows debug+winit+wgpu+NVIDIA startup;
        // 32 MiB growth additionally catches an idle allocation leak.
        ensure!(cpu < 5.0, "idle CPU {cpu:.2}% >= 5% of one core");
        ensure!(peak_rss < 512 * 1048576, "idle RSS >= 512 MiB");
        ensure!(growth < 32 * 1048576, "idle RSS growth >= 32 MiB");
        Ok(())
    });
}

// These validate the measurement code on headless CI too.
#[test]
fn proc_stat_handles_spaces_and_parentheses_in_comm() -> Result<()> {
    let mut fields = vec!["0"; 22];
    fields[0] = "S";
    fields[1] = "11";
    fields[2] = "22";
    fields[11] = "31";
    fields[12] = "9";
    fields[21] = "123";
    let stat = format!("123 (Lumipane (worker)) {}", fields.join(" "));
    let usage = support::parse_stat(&stat, 4096)?;
    assert_eq!(usage.cpu_ticks, 40);
    assert_eq!(usage.rss_bytes, 123 * 4096);
    assert!(support::parse_stat("truncated", 4096).is_err());
    Ok(())
}
