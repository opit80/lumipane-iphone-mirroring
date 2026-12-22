//! Each sample runs in a fresh test process: allocator reuse and parallel tests
//! must not be mistaken for component RSS. No X11, GPU, audio or phone required.
use super::*;
use cosmic_text::FontSystem;
use std::{hint::black_box, process::Command, time::Instant};

fn rss() -> usize {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
    let pages: usize = statm.split_whitespace().nth(1).unwrap().parse().unwrap();
    // SAFETY: sysconf has no pointer arguments or process side effects.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    assert!(page_size > 0);
    pages * page_size as usize
}

fn sample<T>(label: &str, operation: impl FnOnce() -> T) -> T {
    let before = rss();
    let start = Instant::now();
    let value = operation();
    let elapsed = start.elapsed();
    let after = rss();
    eprintln!(
        "O7 {label}: RSS {:.2} -> {:.2} MiB, delta={:.2} MiB, {:.2} ms",
        before as f64 / 1048576.0,
        after as f64 / 1048576.0,
        (after as i64 - before as i64) as f64 / 1048576.0,
        elapsed.as_secs_f64() * 1000.0
    );
    black_box(&value);
    value
}

#[test]
#[ignore = "isolated RSS/startup benchmark; system fonts, no X11/GPU/device"]
fn headless_component_rss() {
    for scenario in [
        "database",
        "legacy-fonts",
        "canvases",
        "shared-fonts",
        "legacy-text",
        "text",
        "pixmaps",
    ] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "linux::canvas::memory_tests::headless_component_rss_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("MIRROR_O7_SCENARIO", scenario)
            .output()
            .unwrap();
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        assert!(
            output.status.success(),
            "{scenario}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

#[test]
#[ignore = "benchmark subprocess; use headless_component_rss"]
fn headless_component_rss_child() {
    let Ok(scenario) = std::env::var("MIRROR_O7_SCENARIO") else {
        return;
    };
    match scenario.as_str() {
        "database" => {
            let db = sample("fontdb catalog", || {
                let mut db = cosmic_text::fontdb::Database::new();
                db.load_system_fonts();
                db
            });
            eprintln!("O7 installed faces={}", db.len());
        }
        "legacy-fonts" => {
            let first = sample("legacy first FontSystem", FontSystem::new);
            let rest = sample("legacy five more FontSystems", || {
                (0..5).map(|_| FontSystem::new()).collect::<Vec<_>>()
            });
            black_box((first, rest));
        }
        "canvases" => {
            let canvases = sample("three Canvas + three Text constructors", || {
                (0..3)
                    .map(|_| (Canvas::new(1, 1).unwrap(), crate::bar::text::Text::new()))
                    .collect::<Vec<_>>()
            });
            black_box(canvases);
        }
        "shared-fonts" => {
            let renderers = sample(
                "shared three Canvas + three Text, fonts initialized",
                || {
                    let renderers = (0..3)
                        .map(|_| (Canvas::new(1, 1).unwrap(), crate::bar::text::Text::new()))
                        .collect::<Vec<_>>();
                    super::text::with_text(|system| black_box(system.fonts.db().len()));
                    renderers
                },
            );
            black_box(renderers);
        }
        "text" | "legacy-text" => {
            let legacy_canvas_fonts =
                (scenario == "legacy-text").then(|| sample("legacy Canvas fonts", FontSystem::new));
            let mut canvas = sample("text Canvas constructor", || {
                Canvas::new(1155, 2450).unwrap()
            });
            sample("touch text canvas before cache measurement", || {
                canvas.pixmap.fill(tiny_skia::Color::WHITE)
            });
            let mut text = sample("text renderer constructor", || {
                if scenario == "legacy-text" {
                    crate::bar::text::Text::legacy()
                } else {
                    crate::bar::text::Text::new()
                }
            });
            sample("first shaped/rasterized text", || {
                text.label(
                    &mut canvas,
                    "Lumipane · Bağlanıyor — iPhone 日本語 📱",
                    Rect {
                        x: 10.0,
                        y: 10.0,
                        w: 1100.0,
                        h: 100.0,
                    },
                    22.75,
                    [255; 4],
                    false,
                );
            });
            sample("1000 changing text draws (cache)", || {
                for i in 0..1000 {
                    canvas.clear();
                    text.label(
                        &mut canvas,
                        &format!("Frame {i}: USB · Wi-Fi — İstanbul"),
                        Rect {
                            x: 10.0,
                            y: 10.0,
                            w: 1100.0,
                            h: 100.0,
                        },
                        22.75 + (i % 8) as f64,
                        [255; 4],
                        false,
                    );
                }
            });
            black_box((canvas, text, legacy_canvas_fonts));
        }
        "pixmaps" => {
            for (w, h) in [(1, 1), (1155, 2450), (3840, 2160), (6720, 3780)] {
                let pixmap = sample(&format!("touched RGBA {w}x{h}"), || {
                    let mut pixmap = tiny_skia::Pixmap::new(w, h).unwrap();
                    pixmap.fill(tiny_skia::Color::WHITE);
                    pixmap
                });
                black_box(pixmap);
            }
        }
        _ => panic!("unknown O7 scenario"),
    }
}
