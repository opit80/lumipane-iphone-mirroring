//! Deterministic CPU previews of the production painters. No X11/GPU/phone.
//! Each scale is rasterized independently; no resized screenshots or mock UI.
use crate::{bar, favorites, layout::Control, onboarding::Welcome, panel, shot, ui};
use anyhow::{Context, Result, ensure};
use input::geom::Rect;
use std::{fmt::Write as _, path::Path, sync::Arc};
use tiny_skia::Pixmap;

const UI: &[&str] = &[
    "connecting",
    "usbmuxd_unreachable",
    "wifi_not_found",
    "picker_two_phones",
    "drop_target",
    "transfer_toast",
    "stats_overlay",
    "welcome_usb",
    "welcome_wifi",
    "disconnected_connect",
    "picker_forget_hover",
];
const BAR: &[&str] = &[
    "hidden",
    "visible",
    "hover",
    "recording",
    "shelf_files",
    "lights_hover",
    "hover_recording",
    "shelf_hover",
    "disconnected",
    "display_muted",
    "status_usb",
    "status_wifi_nobattery",
    "status_hover",
    "status_low_battery",
    "status_long_name",
    "status_narrow",
    "status_shelf",
];
const PANEL: &[&str] = &[
    "handle",
    "handle_frame",
    "card_usb",
    "card_wifi",
    "card_switching",
    "card_adjusting",
    "favorites",
    "search_saf",
    "card_left",
];
const SHOT: &[&str] = &["editor_toolbar_crop_arrow"];

#[test]
#[ignore = "PNG visual QA: set MIRROR_PREVIEW_DIR; requires system fonts, no X11/GPU/device"]
fn linux_preview_pngs() -> Result<()> {
    let directory =
        std::env::var_os("MIRROR_PREVIEW_DIR").context("set MIRROR_PREVIEW_DIR for PNG output")?;
    ensure!(!directory.is_empty(), "MIRROR_PREVIEW_DIR is empty");
    std::fs::create_dir_all(&directory).context("create MIRROR_PREVIEW_DIR")?;
    let directory = std::fs::canonicalize(directory)?;
    let mut index = comparison_index()?;
    let mut failures = Vec::new();
    let mut count = 0;
    for scale in [1.0, 1.75] {
        for (group, states) in [("ui", UI), ("bar", BAR), ("panel", PANEL), ("shot", SHOT)] {
            for state in states {
                let name = format!("{group}_{state}_dark_x{scale:.2}.png");
                let result = match group {
                    "ui" => ui_preview(scale, state),
                    "bar" => bar_preview(scale as f64, state),
                    "panel" => panel_preview(scale as f64, state),
                    "shot" => shot::preview(scale),
                    _ => unreachable!(),
                }
                .and_then(|pixmap| {
                    verify_fixture(group, state, scale, &pixmap)?;
                    save(
                        &directory,
                        &name,
                        &pixmap,
                        group == "bar" && *state == "hidden",
                    )
                });
                match result {
                    Ok((width, height)) => {
                        count += 1;
                        writeln!(
                            index,
                            "OK {name} {width}x{height} physical px | Windows: {} | Linux: {} (production {group} painter, scale {scale})",
                            state_spec(group, state),
                            state_spec(group, state)
                        )?;
                    }
                    Err(error) => {
                        writeln!(index, "FAIL {name}: {error:#}")?;
                        failures.push(format!("{name}: {error:#}"));
                    }
                }
            }
        }
    }
    writeln!(
        index,
        "\nGenerated {count}/{} PNGs this invocation. Render/body: SKIPPED (another worker owns render/gpu/present).",
        (UI.len() + BAR.len() + PANEL.len() + SHOT.len()) * 2
    )?;
    std::fs::write(directory.join("index.txt"), index)?;
    eprintln!("{count} PNGs: {}", directory.display());
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

/// Check the Windows-derived physical extents and transparent/background pixels,
/// not just whether an encoder managed to write a non-empty PNG.
fn verify_fixture(group: &str, state: &str, scale: f32, pixmap: &Pixmap) -> Result<()> {
    let scaled = |v: f32| (v * scale).round() as u32;
    let expected = match group {
        "ui" => (scaled(420.0), scaled(840.0)),
        "bar" => (
            scaled(if state == "status_narrow" { 440.0 } else { 660.0 }),
            scaled(crate::layout::BAR_HEIGHT as f32) + scaled(bar::OVERLAP as f32),
        ),
        "panel" if state == "handle_frame" => (scaled(288.0) + scaled(60.0) - 1, scaled(800.0)),
        "panel" => (scaled(288.0), scaled(800.0)),
        "shot" => (scaled(800.0), scaled(700.0)),
        _ => unreachable!(),
    };
    ensure!(
        (pixmap.width(), pixmap.height()) == expected,
        "wrong physical extent for {group}/{state}"
    );
    let alpha =
        |x: f32, y: f32| pixmap.pixels()[(scaled(y) * pixmap.width() + scaled(x)) as usize].alpha();
    match (group, state) {
        ("ui", "transfer_toast") => {
            ensure!(
                alpha(210.0, 744.0) == 235,
                "toast fill/height/top differs from Windows"
            );
            ensure!(
                alpha(210.0, 741.0) == 0 && alpha(210.0, 777.0) == 0,
                "toast must occupy y=742..776 logical px"
            );
        }
        ("ui", "stats_overlay") => ensure!(
            alpha(398.0, 24.0) == 184 && alpha(398.0, 93.0) == 0,
            "stats must use Windows alpha .72 and 4*15+12 height"
        ),
        ("ui", "drop_target") => ensure!(
            alpha(30.0, 180.0) == 199,
            "drop fill must use Windows alpha .78"
        ),
        ("shot", _) => ensure!(
            pixmap.pixels().iter().all(|p| p.alpha() == 255),
            "editor must stay opaque"
        ),
        _ => {}
    }
    Ok(())
}

fn save(directory: &Path, name: &str, pixmap: &Pixmap, hidden: bool) -> Result<(u32, u32)> {
    let visible = pixmap.pixels().iter().any(|p| p.alpha() > 0);
    ensure!(visible != hidden, "unexpected alpha coverage: {name}");
    // Use tiny-skia's PNG encoder: it unpremultiplies the alpha-shaped chrome.
    let path = directory.join(name);
    pixmap
        .save_png(&path)
        .with_context(|| format!("save {name}"))?;
    let decoded = Pixmap::load_png(&path)?;
    ensure!(
        (decoded.width(), decoded.height()) == (pixmap.width(), pixmap.height()),
        "PNG dimensions changed: {name}"
    );
    Ok((pixmap.width(), pixmap.height()))
}

fn ui_preview(scale: f32, state: &str) -> Result<Pixmap> {
    let s = scale as f64;
    let size = (
        (420.0 * scale).round() as u32,
        (840.0 * scale).round() as u32,
    );
    let view = Rect {
        x: 20.0 * s,
        y: 20.0 * s,
        w: 380.0 * s,
        h: 800.0 * s,
    };
    let phones = [
        device::phones::Phone {
            udid: "preview-usb".into(),
            name: "iPhone 15 Pro".into(),
            ios_version: "27.0".into(),
            usb: true,
            remembered: true,
        },
        device::phones::Phone {
            udid: "preview-wifi".into(),
            name: "iPhone 16".into(),
            ios_version: "27.1".into(),
            usb: false,
            remembered: true,
        },
    ];
    let welcome = Welcome {
        active: if state == "welcome_wifi" { 3 } else { 0 },
    };
    // Feed the same shared status API as main.rs, including Linux recovery text.
    let page = match state {
        "usbmuxd_unreachable" | "welcome_usb" => crate::status::describe(
            &device::DeviceEvent::Disconnected("cannot reach usbmuxd".into()),
        )
        .unwrap(),
        "wifi_not_found" | "welcome_wifi" => crate::status::describe(
            &device::DeviceEvent::Disconnected("no iPhone on USB, and none found on Wi-Fi".into()),
        )
        .unwrap(),
        _ => crate::status::progress_page("Connecting"),
    };
    let mut frame = ui::UiFrame {
        view,
        status: None,
        welcome: None,
        drop_hover: false,
        toast: None,
        disconnected: false,
        hover: None,
        phones: &[],
        display: None,
        stats: None,
    };
    match state {
        "connecting" | "usbmuxd_unreachable" | "wifi_not_found" => {
            frame.status = Some((&page.0, &page.1))
        }
        "welcome_usb" | "welcome_wifi" => {
            frame.status = Some((&page.0, &page.1));
            frame.welcome = Some(&welcome);
        }
        "picker_two_phones" | "picker_forget_hover" => {
            frame.status = Some(("Disconnected", ""));
            frame.disconnected = true;
            frame.phones = &phones;
            frame.hover = Some(if state == "picker_forget_hover" {
                Control::Forget(1)
            } else {
                Control::Phone(0)
            });
        }
        "disconnected_connect" => {
            frame.status = Some(("Disconnected", "Click Connect to mirror your iPhone."));
            frame.disconnected = true;
            frame.hover = Some(Control::Connect);
        }
        "drop_target" => frame.drop_hover = true,
        "transfer_toast" => frame.toast = Some("3 files copied to iPhone"),
        "stats_overlay" => {
            frame.stats = Some(
                "60 fps · 8.4 Mbit/s\nVideo 34 ms · Audio 120 ms\nLost 2 video · 0 audio\nScanout: X11 MSC receipt",
            )
        }
        _ => unreachable!(),
    }
    ui::preview(scale, size, &frame)
}

fn bar_preview(scale: f64, state: &str) -> Result<Pixmap> {
    let mut frame = bar::BarState {
        hover: None,
        shelf: None,
        shelf_media: false,
        disconnected: false,
        display: false,
        recording: false,
        muted: Some(false),
        status: None,
    };
    let status = |name: &str, wifi, battery| {
        Some(bar::BarStatus {
            name: name.into(),
            wifi,
            battery,
        })
    };
    // Variant B ("plain") leaves status None; status_* states are variant A.
    let mut width = 660.0;
    match state {
        "hidden" | "visible" => {}
        "hover" => frame.hover = Some(Control::Screenshot),
        "lights_hover" => frame.hover = Some(Control::Close),
        "recording" | "hover_recording" => {
            frame.recording = true;
            if state == "hover_recording" {
                frame.hover = Some(Control::Record);
            }
        }
        "shelf_files" | "shelf_hover" => {
            frame.shelf = Some("3 files".into());
            if state == "shelf_hover" {
                frame.hover = Some(Control::Shelf);
            }
        }
        "disconnected" => {
            frame.disconnected = true;
            frame.hover = Some(Control::Power);
        }
        "display_muted" => {
            frame.display = true;
            frame.muted = Some(true);
            frame.hover = Some(Control::Display);
        }
        "status_usb" => frame.status = status("iPhone 15 Pro", false, Some(81)),
        "status_wifi_nobattery" => frame.status = status("iPhone 16", true, None),
        "status_hover" => {
            frame.status = status("iPhone 15 Pro", true, Some(54));
            frame.hover = Some(Control::Home);
        }
        "status_low_battery" => {
            frame.status = status("iPhone 15 Pro", false, Some(12));
            frame.recording = true;
        }
        "status_long_name" => {
            frame.status = status("Someone's iPhone 15 Pro Max with a long name", true, Some(81))
        }
        "status_narrow" => {
            frame.status = status("Someone's iPhone 15 Pro Max", false, Some(81));
            width = 440.0;
        }
        "status_shelf" => {
            frame.status = status("iPhone 15 Pro", false, Some(81));
            frame.shelf = Some("3 files".into());
        }
        _ => unreachable!(),
    }
    bar::preview(scale, width, &frame, if state == "hidden" { 0.0 } else { 1.0 })
}

fn panel_preview(scale: f64, state: &str) -> Result<Pixmap> {
    use device::{Transport, session::panel::Brightness};
    if state == "handle_frame" {
        return panel_on_frame(scale);
    }
    let wifi = state == "card_wifi";
    let switching = state == "card_switching";
    let mut rows = vec![
        ("Frame rate", "60 fps".into()),
        ("Bitrate", "8.4 Mbit/s".into()),
        ("Video delay", "34 ms".into()),
        ("Sound delay", "120 ms".into()),
        ("Sound vs. picture", "+86 ms".into()),
        ("Lost packets", "2 video · 0 sound".into()),
        ("Sound dropouts", "1".into()),
        ("Connected for", "1:05".into()),
        ("Battery", "81%".into()),
    ];
    // The battery level is only readable over USB.
    if wifi {
        rows.pop();
    }
    if switching {
        for row in &mut rows {
            row.1 = "—".into();
        }
    }
    let mut info = panel::Info {
        title: if switching { "iPhone" } else { "iPhone 15 Pro" }.into(),
        subtitle: if switching {
            "Switching to USB…"
        } else {
            "iPhone 15 Pro · iOS 27.0"
        }
        .into(),
        link: if switching {
            None
        } else {
            Some(if wifi { Transport::Wifi } else { Transport::Usb })
        },
        switching: switching.then_some(Transport::Usb),
        usb: None,
        wifi: None,
        idle: !switching && state != "card_adjusting",
        rows,
        brightness: if state == "card_adjusting" {
            Brightness::Busy
        } else {
            Brightness::Unchanged
        },
        sound: Some(true),
        auto_rotate: true,
        apps: favorites::View::default(),
    };
    if matches!(state, "favorites" | "search_saf") {
        info.apps.tiles = [
            ("com.apple.mobilesafari", "Safari"),
            ("com.apple.camera", "Camera"),
            ("com.apple.mobilenotes", "Notes"),
            ("com.apple.MobileSMS", "Messages"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (id, name))| {
            // Synthetic premultiplied icons exercise the real cache/bitmap path.
            let mut canvas = super::canvas::Canvas::new(32, 32).unwrap();
            crate::bar::paint::rounded(
                &mut canvas,
                Rect {
                    x: 1.0,
                    y: 1.0,
                    w: 30.0,
                    h: 30.0,
                },
                6.0,
                [
                    [60, 150, 245, 255],
                    [100, 105, 115, 255],
                    [255, 200, 60, 255],
                    [65, 200, 105, 255],
                ][i],
            );
            let mut bgra = canvas.pixmap.data().to_vec();
            for pixel in bgra.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            favorites::Tile {
                id: id.into(),
                name: name.into(),
                starred: true,
                icon: Some(Arc::new(favorites::Icon {
                    width: 32,
                    height: 32,
                    bgra,
                })),
            }
        })
        .collect();
        info.apps.count = info.apps.tiles.len();
    }
    if state == "search_saf" {
        info.apps.editing = true;
        info.apps.query = "saf".into();
        info.apps.rows = info.apps.tiles[..1].to_vec();
        info.apps.total = 1;
    }
    panel::preview(
        scale,
        if state == "card_left" {
            panel::Side::Left
        } else {
            panel::Side::Right
        },
        if state == "handle" { None } else { Some(&info) },
        match state {
            "handle" => Some(panel::Item::Handle),
            "card_switching" => Some(panel::Item::Wifi),
            _ => None,
        },
    )
}

/// The closed panel beside a stand-in for the phone's right edge (frame,
/// a side button), placed the way the panel window overlaps the mirror.
fn panel_on_frame(scale: f64) -> Result<Pixmap> {
    let panel = panel::preview(scale, panel::Side::Right, None, None)?;
    let s = scale;
    let edge = (60.0 * s).round() as u32;
    let mut canvas = super::canvas::Canvas::new(panel.width() + edge - 1, panel.height())?;
    let body = Rect {
        x: -200.0 * s,
        y: 40.0 * s,
        w: edge as f64 + 200.0 * s,
        h: 720.0 * s,
    };
    crate::bar::paint::rounded(&mut canvas, body, 44.0 * s, [92, 92, 98, 255]);
    let glass = Rect {
        x: body.x,
        y: body.y + 4.0 * s,
        w: body.w - 4.0 * s,
        h: body.h - 8.0 * s,
    };
    crate::bar::paint::rounded(&mut canvas, glass, 40.0 * s, [10, 10, 12, 255]);
    let button = Rect {
        x: edge as f64 - 1.0,
        y: 120.0 * s,
        w: 2.5 * s + 1.0,
        h: 70.0 * s,
    };
    crate::bar::paint::rounded(&mut canvas, button, 1.25 * s, [110, 110, 116, 255]);
    canvas.pixmap.draw_pixmap(
        edge as i32 - 1,
        0,
        panel.as_ref(),
        &tiny_skia::PixmapPaint::default(),
        tiny_skia::Transform::identity(),
        None,
    );
    Ok(canvas.pixmap)
}

fn state_spec(group: &str, state: &str) -> &'static str {
    match (group, state) {
        ("ui", "connecting" | "usbmuxd_unreachable" | "wifi_not_found") => {
            "status: 18 em semibold; width .8 view; y=.42h-10s; body 13 em"
        }
        ("ui", "picker_two_phones" | "picker_forget_hover") => {
            "picker: shared layout; heading 21; name 12; detail 12; radius14; USB green dot8"
        }
        ("ui", "drop_target") => "drop: rgba(.07,.09,.20,.78); outline3s; title18; icon44; body13",
        ("ui", "transfer_toast") => "toast: min(.88view,360s)x34s; bottom44s; radius17s; text12.5",
        ("ui", "stats_overlay") => {
            "stats: min(380s,view)x(lines*15s+12s); alpha.72; Consolas12.5/600"
        }
        ("ui", "welcome_usb" | "welcome_wifi") => {
            "welcome: pad26; badge58/r14; heading21; step13.5/detail12; circle22; step70"
        }
        ("ui", "disconnected_connect") => {
            "connect: shared layout; blue(.30,.42,1); title18; pill radius h/2"
        }
        ("bar", "hidden") => "hidden fade alpha=0 (intentionally transparent PNG)",
        ("bar", s) if s.starts_with("status_") => {
            "bar variant A: grouped round-cap icons 20/1.5; hover white .11 r7; centered status name13/600 detail12/500, battery 21x10"
        }
        ("bar", _) => {
            "bar variant B: shared toolbar; body(.155,.155,.165); radius12; icons 20/1.5 grouped + hairline; hover white .11 r7; shelf12/icon15"
        }
        ("panel", "handle" | "handle_frame") => {
            "handle: side button 5x46 on the frame; hit 20 wide, +10 above/below; metal gradient; hover +.16; fade150ms"
        }
        ("panel", _) => {
            "panel: card256 x content (max632)/r14; pad12/inset14; link62/tiles104/phone174/apps310/fav328; details rows24; spring omega20"
        }
        ("shot", _) => {
            "editor: top108/footer34; text Segoe UI12; radius5; outline2; crop outline1.5/handle3.5; shared tool model"
        }
        _ => unreachable!(),
    }
}

struct Source {
    path: &'static str,
    text: &'static str,
}
impl Source {
    fn cite(&self, anchor: &str) -> Result<String> {
        let (scope, needle) = anchor.split_once(" >> ").unwrap_or(("", anchor));
        let start = self
            .text
            .lines()
            .position(|line| line.contains(scope))
            .with_context(|| format!("missing scope {}: {scope}", self.path))?;
        // Match Rust tokens across rustfmt line breaks while retaining the
        // original starting line for source citations.
        let compact = |text: &str| {
            text.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        };
        let mut normalized = String::new();
        let mut lines = Vec::new();
        for (line, value) in self.text.lines().enumerate().skip(start) {
            for c in value.chars().filter(|c| !c.is_whitespace()) {
                normalized.push(c);
                lines.extend(std::iter::repeat_n(line, c.len_utf8()));
            }
        }
        let offset = normalized
            .find(&compact(needle))
            .with_context(|| format!("missing anchor {}: {anchor}", self.path))?;
        let line = lines[offset];
        let value = self
            .text
            .lines()
            .skip(line)
            .take(3)
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" ");
        Ok(format!("{}:{} {}", self.path, line + 1, value))
    }
}
macro_rules! source {
    ($path:literal) => {
        Source {
            path: concat!("crates/app/src/", $path),
            text: include_str!(concat!("../", $path)),
        }
    };
}

fn comparison_index() -> Result<String> {
    let mut out = String::from(
        "Lumipane P2b — production CPU painter previews\n\
        UNITS: Windows ui/bar/panel/shot targets use 96 DPI; CreateTextFormat passes em*scale.\n\
        Therefore physical font px = em DIP * scale * (96/96); do NOT multiply by 96/72.\n\
        Cosmic Metrics.font_size is physical em px, not cap height or line height.\n\
        Logical geometry is multiplied by scale exactly once; shared pointer/layout coordinates are physical.\n\
        Font line spacing uses the selected font's (ascent-descent+leading)/units_per_em, not 1.35em.\n\
        Windows float RGBA -> Linux bytes uses round(value*255); premultiplied RGBA is unpremultiplied by the PNG encoder.\n\
        PALETTE: dark only, as on Windows. Alpha-shaped regions need a dark viewer background.\n\
        LIMITS: source/geometry parity is checked; DirectWrite vs Swash rasterization is not byte-identical.\n\
        Segoe/Consolas must be installed for matching glyph outlines/metrics; no Microsoft fonts are bundled.\n\
        Missing text fonts use system sans/mono. Missing Segoe icons use vector silhouettes (panel close uses ×).\n\
        No Windows screenshot baseline was available; these PNGs are Linux painter output, not a pixel-diff proof.\n\
        No X11/GPU/device is opened. Sample phone data, app icons and screenshot are synthetic.\n\
        Windows/Linux status recovery COPY is intentionally platform-specific (usbmuxd/firewall).\n\
        Render/body preview is OUT OF SCOPE; another worker owns render/gpu/present/main.\n\n",
    );
    let fonts = cosmic_text::FontSystem::new();
    for family in [
        "Segoe UI",
        "Segoe UI Variable Display",
        "Segoe UI Variable Text",
        "Consolas",
        "Segoe Fluent Icons",
        "Segoe MDL2 Assets",
    ] {
        let found = fonts
            .db()
            .faces()
            .any(|face| face.families.iter().any(|(name, _)| name == family));
        writeln!(
            out,
            "FONT {family}: {}",
            if found {
                "installed"
            } else {
                "MISSING (fallback; exact glyph parity unavailable)"
            }
        )?;
    }
    out.push_str("\nComparison / correction log: old Linux -> final (logical units unless stated) | Windows source/value | Linux source/value\n");
    let uw = source!("ui.rs");
    let ul = source!("linux/ui.rs");
    let bw = source!("bar.rs");
    let bl = source!("linux/bar/paint.rs");
    let ba = source!("linux/bar.rs");
    let bt = source!("linux/bar/text.rs");
    let pw = source!("panel.rs");
    let pl = source!("linux/panel.rs");
    let pc = source!("panel/common.rs");
    let pp = source!("linux/panel/paint.rs");
    let pd = source!("linux/panel/draw.rs");
    let sw = source!("shot/window.rs");
    let sl = source!("linux/shot/window.rs");
    let spw = source!("shot/paint.rs");
    let spl = source!("linux/shot/paint.rs");
    for (label, w, wa, l, la) in [
        (
            "ui.title: 20/700 -> 18/600; both 18 em",
            &uw,
            "let title = fmt",
            &ul,
            "Self::Title => 18.0",
        ),
        (
            "ui.body: 13/400 == 13/400 (no point/px conversion)",
            &uw,
            "let body = fmt",
            &ul,
            "Self::Body => 13.0",
        ),
        (
            "ui.heading: picker21/welcome24 -> 21/600",
            &uw,
            "let heading = fmt",
            &ul,
            "Self::Heading => 21.0",
        ),
        (
            "ui.step title: 14/700 -> 13.5/600",
            &uw,
            "let step_title = fmt",
            &ul,
            "Self::StepTitle => 13.5",
        ),
        (
            "ui.step detail/picker detail: 11 -> 12/400",
            &uw,
            "let step_detail = fmt",
            &ul,
            "Self::StepDetail => 12.0",
        ),
        (
            "ui.step number: embedded text -> circle + 11.5/600",
            &uw,
            "let step_num = fmt",
            &ul,
            "Self::StepNum => 11.5",
        ),
        (
            "ui.picker name: 14/700 -> 12/600; no-wrap/center-y",
            &uw,
            "let chip = fmt",
            &ul,
            "Self::Chip => 12.0",
        ),
        (
            "ui.toast font: 13 -> 12.5/400",
            &uw,
            "let toast = fmt",
            &ul,
            "Self::Toast => 12.5",
        ),
        (
            "ui.stats: sans11/400 -> Consolas12.5/600",
            &uw,
            "let mono = fmt",
            &ul,
            "Self::Mono => 12.5",
        ),
        (
            "ui.grey: [170,170,180] -> [158,158,168] == round(.62,.62,.66)*255",
            &uw,
            "fn status_page >> rgba(0.62",
            &ul,
            "const GREY:",
        ),
        (
            "ui.status width: .84 -> .80 view",
            &uw,
            "fn status_page >> let w = view.w * 0.8",
            &ul,
            "fn status( >> let width = v.w * 0.8",
        ),
        (
            "ui.status title y/h: cy-45/60 -> cy-10/30; detail cy+24/100 -> cy+28/.4view.h",
            &uw,
            "fn status_page >> self.text(title",
            &ul,
            "fn status( >> self.text(title",
        ),
        (
            "ui.status icon: absent -> phone44 in 80x70 slot at cy-90, grey(.6,.6,.63)",
            &uw,
            "fn status_page >> self.text(GLYPH_PHONE",
            &ul,
            "fn status( >> self.icon(",
        ),
        (
            "ui.connect: opaque darker RGB -> (.30,.42,1,.88), hover alpha1; font15->18; y+8s -> y-1 physical px",
            &uw,
            "fn page_button >> let a =",
            &ul,
            "fn button( >> self.fill(",
        ),
        (
            "ui.drop: [18,24,51,220] -> [18,23,51,199]; radius shared; add blue3s outline",
            &uw,
            "rgba(0.07, 0.09, 0.20, 0.78)",
            &ul,
            "rgba(0.07, 0.09, 0.20, 0.78)",
        ),
        (
            "ui.drop title: grey16 -> white18; y=.45h -> .45h-10s; add paste44 icon and detail13",
            &uw,
            "fn drop_target >> self.text(GLYPH_PASTE",
            &ul,
            "fn drop_target >> self.icon(",
        ),
        (
            "ui.toast width: view-24s -> min(.88view,360s); height58 -> 34; bottom18 -> 44; radius10 -> 17",
            &uw,
            "fn toast( >> let w =",
            &ul,
            "fn toast( >> let w =",
        ),
        (
            "ui.toast height: 58 -> 34",
            &uw,
            "let h = 34.0 * s",
            &ul,
            "let h = 34.0 * s",
        ),
        (
            "ui.toast fill: [24,24,28,235] -> [26,26,28,235]; text inset8 -> 12",
            &uw,
            "rgba(0.10, 0.10, 0.11, 0.92)",
            &ul,
            "rgba(0.10, 0.10, 0.11, 0.92)",
        ),
        (
            "ui.stats width400 -> 380; line16 -> 15; min lines0 -> 1; pad6 unchanged",
            &uw,
            "w: (380.0 * s).min(view.w)",
            &ul,
            "w: (380.0 * s).min(v.w)",
        ),
        (
            "ui.stats alpha210 -> 184 == round(.72*255); green(.6,1,.6) unchanged",
            &uw,
            "rgba(0.0, 0.0, 0.0, 0.72)",
            &ul,
            "rgba(0.0, 0.0, 0.0, 0.72)",
        ),
        (
            "ui.picker heading h36 -> 30; detail y40/h48 -> y38/h40",
            &uw,
            "fn picker_page >> top + 38.0",
            &ul,
            "fn picker( >> top + 38.0",
        ),
        (
            "ui.picker fill: opaque grey -> white alpha.07/.14; radius14 unchanged; add hover outline1.5s/.9",
            &uw,
            "let a = if over_row",
            &ul,
            "if over_row { 0.14 } else { 0.07 }",
        ),
        (
            "ui.picker name x12/y7 -> x52/y9; detail x12/y33 -> x52/y29; USB dot8 + offset13; icon15 in34s slot",
            &uw,
            "let text_x = icon.x",
            &ul,
            "let text_x = icon.x",
        ),
        (
            "ui.forget hover: missing fill -> red alpha.18/r8; text12 -> 12.5; hide empty iOS prefix",
            &uw,
            "rgba(1.0, 0.35, 0.35, 0.18)",
            &ul,
            "rgba(1.0, 0.35, 0.35, 0.18)",
        ),
        (
            "ui.welcome: pad20/centered440 block -> pad26/y=.09h; badge58/r14 added",
            &uw,
            "let pad = 26.0 * s",
            &ul,
            "let pad = 26.0 * s",
        ),
        (
            "ui.welcome: heading Mirror your iPhone -> Welcome to Lumipane; same Windows copy",
            &uw,
            "self.text(\"Welcome to Lumipane\"",
            &ul,
            "self.text(\"Welcome to Lumipane\"",
        ),
        (
            "ui.welcome steps: numbered lines every66 -> circles22/gap12/every70; now title after6/detail+21",
            &uw,
            "y += 70.0 * s",
            &ul,
            "y += 70.0 * s",
        ),
        (
            "ui.welcome state palette: approximate green/blue/grey -> exact Windows Done/Active/Pending rgba",
            &uw,
            "rgba(0.20, 0.78, 0.35, 1.0)",
            &ul,
            "fn welcome( >> rgba(0.20, 0.78, 0.35, 1.0)",
        ),
        (
            "text families: generic sans -> Windows Segoe Variable Display/Text, Segoe UI, Consolas when installed",
            &uw,
            "let title = fmt",
            &ul,
            "Self::Title | Self::Heading =>",
        ),
        (
            "text spacing: fixed1.35em -> selected font metrics; fractional origins retained; DWrite/Swash raster difference remains",
            &bw,
            "size * scale, w!(\"en-us\")",
            &bt,
            "m.ascent - m.descent + m.leading",
        ),
        (
            "rounded corners: quadratic approximation -> circular cubic k=.5522848 (ui/panel/shot use bar's existing path)",
            &pw,
            "let radius = 14.0 * s",
            &bl,
            "let k = rad * 0.552_284_8",
        ),
        (
            "bar.body already equivalent [40,40,42] == round(.155,.155,.165)*255",
            &bw,
            "let body = rgba",
            &bl,
            "const BODY: [u8; 4] = [40, 40, 42",
        ),
        (
            "bar.radius12 unchanged",
            &bw,
            "let r = (12.0 * s)",
            &bl,
            "12.0 * scale,",
        ),
        (
            "bar.hairline + square overlap -> Linux free-standing pill, all corners r12, no hairline",
            &bw,
            "t.bar.h - 1.0",
            &bl,
            "every corner rounded alike",
        ),
        (
            "bar.lights: same RGB fills; Linux r6/step20 shared layout, darker ring, top sheen, vector ×/−/full-screen glyphs instead of 9/600 text",
            &bw,
            "Control::Close => rgba",
            &bl,
            "Control::Close => ([255, 95, 87",
        ),
        (
            "bar.hover radius6/alpha.18 -> Linux redesign radius7/alpha.11",
            &bw,
            "rgba(1.0, 1.0, 1.0, 0.18)",
            &bl,
            "const HOVER: [u8; 4] = [255, 255, 255, 28]",
        ),
        (
            "bar.recording RGB(1,.33,.30) text stop -> Linux red filled circle (255,69,58) with white stop square",
            &bw,
            "let col = if c == Control::Record",
            &bl,
            "fill_color = RED",
        ),
        (
            "bar.shelf (.30,.38,.98)/alpha.85 or1 -> Linux system blue (10,132,255)/alpha.88 or1, radius h/2 unchanged",
            &bw,
            "rgba(0.30, 0.38, 0.98, a)",
            &bl,
            "[BLUE[0], BLUE[1], BLUE[2], alpha]",
        ),
        (
            "bar.icons Segoe 15 -> Linux vector 20-unit grid, stroke1.5 round caps/joins, grouped with hairline",
            &bw,
            "let icons = fmt",
            &bl,
            "const ICON_STROKE: f64 = 1.5",
        ),
        (
            "bar.font shelf12 semibold unchanged; chip icon11 -> vector 15 stroke1.25",
            &bw,
            "let chip = fmt",
            &bl,
            "12.0 * scale, WHITE, false",
        ),
        (
            "panel.fonts size/weight/alignment unchanged; generic sans -> exact Windows family requests",
            &pw,
            "title: fmt(",
            &pp,
            "family: \"Segoe UI Variable Display\"",
        ),
        (
            "panel.close: × fallback -> prefer actual E711 icon font when installed",
            &pw,
            "self.text(\"\\u{E711}\"",
            &pp,
            "self.text.symbol(",
        ),
        (
            "panel.rounding: use D2D circular geometry for card/handle/controls/shadows",
            &pw,
            "fn fill(",
            &pd,
            "crate::bar::paint::rounded(",
        ),
        (
            "panel.card radius14/shadows4*2.5s/offset2s/alpha.05 unchanged",
            &pw,
            "for i in 1..=4",
            &pd,
            "for i in 1..=4",
        ),
        (
            "panel.card hairline grow1 physical px unchanged (do not scale)",
            &pw,
            "self.fill(grow(card, 1.0)",
            &pd,
            "self.fill(grow(card, 1.0)",
        ),
        (
            "panel.connection track LINK_Y x30/r9; selected grey inset2/r7; switch target accent .28",
            &pw,
            "let track = at(INSET, LINK_Y",
            &pd,
            "let track = at(INSET, LINK_Y",
        ),
        (
            "panel.handle side button on the frame; metal gradient; hit column + reach",
            &pw,
            "fn draw_handle",
            &pd,
            "fn draw_handle",
        ),
        (
            "panel.phone group PHONE_Y+18; rows34 (brightness, sound, auto-rotate); no notes",
            &pw,
            "at(INSET, PHONE_Y",
            &pd,
            "at(INSET, PHONE_Y",
        ),
        (
            "panel.switch38x22/knob9",
            &pw,
            "w: 38.0 * s, h: 22.0 * s",
            &pd,
            "w: 38.0 * s, h: 22.0 * s",
        ),
        (
            "panel.apps APPS_Y/edit-6/icons34/labels+37/h15",
            &pw,
            "at(INSET, APPS_Y",
            &pd,
            "at(INSET, APPS_Y",
        ),
        (
            "panel.search field48x30/r8/inset8; rows28 icons/gap40/star28; footer568/592 unchanged",
            &pw,
            "at(INSET, 48.0, inner, 30.0)",
            &pd,
            "at(INSET, 48.0, inner, 30.0)",
        ),
        (
            "shot.font: generic wrapped canvas12 -> Segoe UI12/400, no-wrap, center both axes",
            &sw,
            "let f = dw.CreateTextFormat",
            &sl,
            "family: \"Segoe UI\"",
        ),
        (
            "shot.button fill/outline: quadratic -> shared circular r5; stroke2 unchanged",
            &sw,
            "radiusX: 5.0 * self.scale",
            &sl,
            "crate::bar::paint::rounded_path(canvas_rect(a)",
        ),
        (
            "shot.toolbar RGB[39,40,47]; enabled/selected/hover/disabled palette unchanged",
            &sw,
            "let surface =",
            &sl,
            "[39, 40, 47, 255]",
        ),
        (
            "shot.viewport inset18/top+12/footer+12 unchanged",
            &sw,
            "Area { left: 18.0 * self.scale",
            &sl,
            "left: 18.0 * self.scale",
        ),
        (
            "shot.tools6 columns max108; swatches24/gap30; actions max88 unchanged",
            &sw,
            "let cell =",
            &sl,
            "let cell =",
        ),
        (
            "shot.crop dim alpha.72, outline1.5, handle3.5 unchanged",
            &sw,
            "let handle = 3.5",
            &sl,
            "let handle = 3.5",
        ),
        (
            "shot.stroke caps/joins round; pen dot and shared arrow_head unchanged",
            &spw,
            "startCap: D2D1_CAP_STYLE_ROUND",
            &spl,
            "line_cap: LineCap::Round",
        ),
        (
            "shot.highlight alpha.32 -> byte82 equivalent; width6x unchanged",
            &spw,
            "s.width * 6.0",
            &spl,
            "s.width * 6.0",
        ),
    ] {
        writeln!(out, "{label} | {} | {}", w.cite(wa)?, l.cite(la)?)?;
    }
    for name in ["SHOW", "HIDE", "SLIDE", "OVERLAP"] {
        let anchor = format!("const {name}:");
        writeln!(
            out,
            "bar.{name} unchanged | {} | {}",
            bw.cite(&anchor)?,
            ba.cite(&anchor)?
        )?;
    }
    writeln!(
        out,
        "panel geometry/state/content share one Windows/Linux implementation via include! | {} | {}",
        pw.cite("include!(\"panel/common.rs\")")?,
        pl.cite("include!(\"../panel/common.rs\")")?
    )?;
    for name in [
        "CARD_W",
        "CARD_H",
        "HANDLE_ZONE",
        "HANDLE_W",
        "HANDLE_H",
        "GAP",
        "PAD",
        "INSET",
        "LINK_Y",
        "TILES_Y",
        "PHONE_Y",
        "APPS_Y",
        "FAV_Y",
        "DETAIL_H",
        "HANDLE_AT",
        "HANDLE_REACH",
        "HANDLE_CLEAR_MM",
        "OMEGA",
        "FADE",
        "REFRESH",
    ] {
        let anchor = format!("const {name}:");
        writeln!(
            out,
            "panel.{name} shared Windows/Linux source (single implementation) | {}",
            pc.cite(&anchor)?
        )?;
    }
    for name in ["BODY", "ACCENT", "GREEN", "ACCENT_TEXT"] {
        let anchor = format!("const {name}:");
        writeln!(
            out,
            "panel.{name} same float RGBA on both | {} | {}",
            pw.cite(&anchor)?,
            pp.cite(&anchor)?
        )?;
    }
    for name in ["TOP", "FOOT", "BG", "TEXT", "ACCENT"] {
        let anchor = format!("const {name}:");
        writeln!(
            out,
            "shot.{name} unchanged | {} | {}",
            sw.cite(&anchor)?,
            sl.cite(&anchor)?
        )?;
    }
    let model = source!("shot/model.rs");
    for name in ["COLORS", "WIDTHS"] {
        writeln!(
            out,
            "shot.{name} shared Windows/Linux source | {}",
            model.cite(&format!("const {name}:"))?
        )?;
    }
    out.push_str("\nEXPORTS (only these entries belong to this invocation; ignore stale directory contents):\n");
    Ok(out)
}
