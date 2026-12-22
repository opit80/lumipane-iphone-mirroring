//! Decode native XImage RGB masks/stride/byte order, deliberately ignoring alpha.
//! NVIDIA's opaque Vulkan surface and premultiplied ARGB must share this oracle.
use super::*;
use x11rb::protocol::xproto::{ImageFormat, ImageOrder};

pub(super) struct Image {
    width: usize,
    height: usize,
    rgb: Vec<[u8; 3]>,
}

impl Desktop {
    pub(super) fn capture(&self, window: Window) -> Result<Image> {
        let geometry = self.connection.get_geometry(window)?.reply()?;
        let attributes = self.connection.get_window_attributes(window)?.reply()?;
        ensure!(
            attributes.map_state == MapState::VIEWABLE,
            "GetImage needs a mapped window"
        );
        let reply = self
            .connection
            .get_image(
                ImageFormat::Z_PIXMAP,
                window,
                0,
                0,
                geometry.width,
                geometry.height,
                u32::MAX,
            )?
            .reply()
            .context("X11 GetImage (keep test window unobscured and on screen)")?;
        let setup = self.connection.setup();
        let format = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == reply.depth)
            .context("unknown XImage depth")?;
        let visual = setup.roots[self.screen]
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == attributes.visual)
            .context("unknown X11 visual")?;
        let bytes = usize::from(format.bits_per_pixel) / 8;
        ensure!(
            (2..=4).contains(&bytes) && format.bits_per_pixel % 8 == 0,
            "unsupported XImage pixel format: {format:?}"
        );
        let width = usize::from(geometry.width);
        let height = usize::from(geometry.height);
        let pad = usize::from(format.scanline_pad);
        ensure!(
            pad > 0 && pad % 8 == 0,
            "unsupported XImage scanline padding"
        );
        let stride = (width * usize::from(format.bits_per_pixel)).div_ceil(pad) * (pad / 8);
        ensure!(reply.data.len() >= stride * height, "truncated XImage");
        let mut rgb = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let p = &reply.data[y * stride + x * bytes..][..bytes];
                let value = native_pixel(p, setup.image_byte_order == ImageOrder::LSB_FIRST);
                rgb.push([
                    channel(value, visual.red_mask),
                    channel(value, visual.green_mask),
                    channel(value, visual.blue_mask),
                ]);
            }
        }
        Ok(Image { width, height, rgb })
    }
}

fn native_pixel(bytes: &[u8], little: bool) -> u32 {
    if little {
        bytes
            .iter()
            .enumerate()
            .fold(0, |value, (i, b)| value | (u32::from(*b) << (i * 8)))
    } else {
        bytes
            .iter()
            .fold(0, |value, b| (value << 8) | u32::from(*b))
    }
}
fn channel(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max = mask >> shift;
    (((value & mask) >> shift) as u64 * 255 / u64::from(max)) as u8
}

impl Image {
    pub(super) fn visible_rgb(&self) -> usize {
        self.rgb
            .iter()
            .filter(|p| p.iter().copied().max().unwrap() > 12)
            .count()
    }
    fn crop(&self, rect: (usize, usize, usize, usize)) -> Result<Self> {
        let (x, y, width, height) = rect;
        ensure!(
            width > 0 && height > 0 && x + width <= self.width && y + height <= self.height,
            "invalid image crop {rect:?}"
        );
        let mut rgb = Vec::with_capacity(width * height);
        for row in y..y + height {
            rgb.extend_from_slice(&self.rgb[row * self.width + x..row * self.width + x + width]);
        }
        Ok(Self { width, height, rgb })
    }
    fn from_preview(path: &Path) -> Result<Self> {
        let pixmap = tiny_skia::Pixmap::load_png(path)
            .with_context(|| format!("load CPU preview {}", path.display()))?;
        // Pixmap is premultiplied: transparent background becomes black. Keep
        // foreground RGB as on the real dark screen; alpha itself is not scored.
        Ok(Self {
            width: pixmap.width() as usize,
            height: pixmap.height() as usize,
            rgb: pixmap
                .pixels()
                .iter()
                .map(|p| [p.red(), p.green(), p.blue()])
                .collect(),
        })
    }
    fn signature(&self) -> Result<Signature> {
        let mut foreground = [0.0; 8];
        let mut blue = 0;
        let mut light = 0;
        let mut brightest = 0;
        let mut darkest = 255;
        let mut count = 0;
        for [r, g, b] in &self.rgb {
            let luminance = (u32::from(*r) * 54 + u32::from(*g) * 183 + u32::from(*b) * 19) / 256;
            brightest = brightest.max(luminance);
            darkest = darkest.min(luminance);
            // Background/body/shadow colours are excluded. Conditional foreground
            // histograms tolerate font rasterization, DPI and alpha presentation.
            if luminance > 90 {
                foreground[(luminance as usize * 8 / 256).min(7)] += 1.0;
                count += 1;
            }
            if *b > 100 && i32::from(*b) - i32::from(*r) > 35 && i32::from(*b) - i32::from(*g) > 15
            {
                blue += 1;
            }
            if luminance > 170 {
                light += 1;
            }
        }
        ensure!(
            brightest > 170 && brightest - darkest > 100 && count > 100,
            "black/transparent/flat image: range={darkest}..{brightest}, foreground={count}"
        );
        let pixels = self.rgb.len() as f64;
        for bin in &mut foreground {
            *bin /= count as f64;
        }
        Ok(Signature {
            histogram: foreground,
            coverage: count as f64 / pixels,
            blue_fraction: blue as f64 / pixels,
            light_fraction: light as f64 / pixels,
        })
    }
}
#[derive(Debug)]
struct Signature {
    histogram: [f64; 8],
    coverage: f64,
    blue_fraction: f64,
    light_fraction: f64,
}
impl Signature {
    fn compare(&self, reference: &Self) -> Result<()> {
        let distance = self
            .histogram
            .iter()
            .zip(reference.histogram)
            .map(|(a, b)| (a - b).abs())
            .sum::<f64>()
            / 2.0;
        let coverage_ratio = self.coverage / reference.coverage;
        let blue_ratio = self.blue_fraction / self.coverage;
        let reference_blue = reference.blue_fraction / reference.coverage;
        ensure!(
            distance < 0.40,
            "welcome foreground histogram distance={distance:.3} >= .40; live={self:?}; reference={reference:?}"
        );
        ensure!(
            (0.25..4.0).contains(&coverage_ratio),
            "welcome foreground coverage ratio {coverage_ratio:.3} outside .25..4"
        );
        ensure!(
            self.blue_fraction > 0.0005
                && self.light_fraction > 0.001
                && (blue_ratio - reference_blue).abs() < 0.30,
            "welcome needs both blue badge/steps and light text; live={self:?}; reference={reference:?}"
        );
        eprintln!(
            "welcome RGB histogram distance={distance:.3}, coverage ratio={coverage_ratio:.3}; live={self:?}; reference={reference:?} (alpha ignored)"
        );
        Ok(())
    }
}

// Independent acceptance oracle for the initial 828x1792 XR/11 body from
// state.rs/models.rs. Source guards force an explicit review on model changes.
fn body_margin() -> Result<f64> {
    ensure!(
        include_str!("../../src/state.rs")
            .contains("const DEFAULT_SCREEN: (u32, u32) = (828, 1792);"),
        "default phone changed: update smoke geometry/preview crop"
    );
    let models = include_str!("../../src/models.rs");
    ensure!(
        models.contains("const CLEAR: f64 = 1.8;")
            && models.contains("(75.7, 150.9), 8.3, (828, 1792), 326.0"),
        "default phone body changed: review smoke oracle"
    );
    let pixels_per_mm: f64 = 326.0 / 25.4;
    let border_x = (75.7 - 828.0 / pixels_per_mm) / 2.0;
    let border_y = (150.9 - 1792.0 / pixels_per_mm) / 2.0;
    Ok((border_x.max(border_y) + 1.8) * pixels_per_mm)
}
pub(super) fn expected_size(work: (u32, u32)) -> Result<(u32, u32)> {
    let main = include_str!("../../src/main.rs");
    let sizes = main
        .split("const SIZES: [f64; 4] = [")
        .nth(1)
        .and_then(|s| s.split(']').next())
        .context("main.rs SIZES declaration changed")?;
    let sizes: Vec<f64> = sizes
        .split(',')
        .map(|s| s.trim().parse())
        .collect::<std::result::Result<_, _>>()?;
    let level: usize = main
        .split("const DEFAULT_SIZE: usize = ")
        .nth(1)
        .and_then(|s| s.split(';').next())
        .context("main.rs DEFAULT_SIZE changed")?
        .trim()
        .parse()?;
    let fraction = *sizes.get(level).context("DEFAULT_SIZE out of bounds")?;
    let margin = body_margin()?;
    let base = (828.0 + 2.0 * margin, 1792.0 + 2.0 * margin);
    let target = (f64::from(work.0) * fraction / base.0).min(f64::from(work.1) * fraction / base.1);
    let mut best = None;
    let mut distance = f64::INFINITY;
    for ratio in [1.0, 0.75, 2.0 / 3.0]
        .into_iter()
        .chain((2..=828).map(|n| 1.0 / f64::from(n)))
    {
        let size = (
            (base.0 * ratio).ceil() as u32,
            (base.1 * ratio).ceil() as u32,
        );
        if size.0 <= work.0 && size.1 <= work.1 && (ratio - target).abs() < distance {
            distance = (ratio - target).abs();
            best = Some(size);
        }
    }
    best.context("no sharp phone size fits monitor")
}

impl Session {
    pub(crate) fn check_content(&mut self) -> Result<()> {
        let directory = self.previews()?;
        // Fractional scale fixture exercises the same production welcome painter.
        let reference = Image::from_preview(&directory.join("ui_welcome_usb_dark_x1.75.png"))?;
        ensure!(
            (reference.width, reference.height) == (735, 1470),
            "unexpected preview dimensions"
        );
        let reference = reference.crop((35, 35, 665, 1400))?.signature()?;
        let start = Instant::now();
        let last_error = loop {
            self.alive()?;
            let check = (|| -> Result<()> {
                let live = self.desktop.capture(self.window)?;
                let m = body_margin()?;
                let ratio = (live.width as f64 / (828.0 + 2.0 * m))
                    .min(live.height as f64 / (1792.0 + 2.0 * m));
                let b = m * ratio;
                let fit = ((live.width as f64 - 2.0 * b) / 828.0)
                    .min((live.height as f64 - 2.0 * b) / 1792.0);
                let w = (828.0 * fit + 1e-9).floor() as usize;
                let h = (1792.0 * fit + 1e-9).floor() as usize;
                let x = ((live.width - w) as f64 / 2.0).round() as usize;
                let y = ((live.height - h) as f64 / 2.0).round() as usize;
                live.crop((x, y, w, h))?.signature()?.compare(&reference)
            })();
            match check {
                Ok(()) => return Ok(()),
                Err(error) if start.elapsed() >= START_TIMEOUT => break error,
                Err(_) => thread::sleep(Duration::from_millis(200)),
            }
        };
        Err(last_error.context("welcome pixels did not match CPU preview within 10s"))
    }
    fn previews(&mut self) -> Result<PathBuf> {
        if let Some(directory) = std::env::var_os("MIRROR_SMOKE_PREVIEW_DIR") {
            return Ok(directory.into());
        }
        // Integration tests cannot import private binary modules. Reuse the
        // existing unit harness, never duplicate its production UI painter or
        // run nested Cargo. `cargo test -p app --no-run` builds this sibling.
        let deps = std::env::current_exe()?
            .parent()
            .context("test exe directory")?
            .to_owned();
        let mut candidates = Vec::new();
        for entry in fs::read_dir(deps)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with("Lumipane-")
                && path.extension().is_none()
                && entry.metadata()?.permissions().mode() & 0o111 != 0
            {
                candidates.push((entry.metadata()?.modified()?, path));
            }
        }
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        const TEST: &str = "linux::preview_tests::linux_preview_pngs";
        for (i, (_, candidate)) in candidates.into_iter().enumerate() {
            let mut command = self.sandbox.command(&candidate);
            command.args(["--list", "--format", "terse"]);
            let probe = Process::spawn(command, &self.sandbox.0, &format!("preview-probe-{i}"))?;
            self.processes.push(probe);
            let probe = self.processes.last_mut().unwrap();
            if !probe.wait(EXIT_TIMEOUT)?.success()
                || !fs::read_to_string(&probe.stdout)?
                    .lines()
                    .any(|line| line == format!("{TEST}: test"))
            {
                continue;
            }
            let directory = self.sandbox.0.join("previews");
            let mut command = self.sandbox.command(candidate);
            command
                .args([
                    "--exact",
                    TEST,
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("MIRROR_PREVIEW_DIR", &directory);
            let producer = Process::spawn(command, &self.sandbox.0, "preview-producer")?;
            self.processes.push(producer);
            let status = self
                .processes
                .last_mut()
                .unwrap()
                .wait(Duration::from_secs(90))?;
            ensure!(
                status.success(),
                "production CPU preview generator failed: {status}"
            );
            return Ok(directory);
        }
        bail!(
            "no app unit-test harness found: first run cargo test --offline -p app --no-run, or generate linux::preview_tests::linux_preview_pngs and set MIRROR_SMOKE_PREVIEW_DIR"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_rgb_masks_ignore_alpha_and_handle_byte_order() {
        for alpha in [0, 128, 255] {
            let pixel = native_pixel(&[30, 20, 10, alpha], true);
            assert_eq!(
                [
                    channel(pixel, 0xff0000),
                    channel(pixel, 0xff00),
                    channel(pixel, 0xff)
                ],
                [10, 20, 30]
            );
            assert_eq!(native_pixel(&[alpha, 10, 20, 30], false), pixel);
        }
        assert_eq!(channel(0x3ff00000, 0x3ff00000), 255); // 30-bit visual
        assert_eq!(channel(0x07e0, 0x07e0), 255); // RGB565
    }
    #[test]
    fn flat_images_cannot_pass_the_preview_comparison() {
        for rgb in [[0, 0, 0], [40, 40, 40], [255, 255, 255], [30, 90, 255]] {
            let image = Image {
                width: 100,
                height: 100,
                rgb: vec![rgb; 10000],
            };
            assert!(image.signature().is_err(), "flat image {rgb:?}");
        }
    }
    #[test]
    fn initial_4k_size_includes_body_and_sharp_ratio() -> Result<()> {
        assert_eq!(expected_size((3840, 2080))?, (1019, 1983));
        assert_eq!(expected_size((1920, 1040))?, (510, 992));
        Ok(())
    }
}
