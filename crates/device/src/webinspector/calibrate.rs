//! Where Safari's web view sits on the phone's screen, for a real tap at an
//! element: the page's own picture (Page.snapshotRect of the viewport) is
//! looked for in the phone's screenshot. The web view spans the screen's
//! width in portrait, so only the vertical offset is unknown; the middle of
//! the page picture is matched (Safari's bars may cover its top and bottom).
//! A page without enough detail to place (a blank screen) is refused rather
//! than guessed.

use std::io::Cursor;

use anyhow::{Context, Result, bail};

/// A grayscale picture.
#[derive(Debug, Clone)]
pub struct Gray {
    pub width: usize,
    pub height: usize,
    pub px: Vec<u8>,
}

impl Gray {
    fn at(&self, x: usize, y: usize) -> u8 {
        self.px[y * self.width + x]
    }

    pub fn decode(png_bytes: &[u8]) -> Result<Self> {
        let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().context("PNG header")?;
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).context("PNG pixels")?;
        let samples = info.color_type.samples();
        let (width, height) = (info.width as usize, info.height as usize);
        let mut px = Vec::with_capacity(width * height);
        for p in buf[..info.buffer_size()].chunks_exact(samples) {
            px.push(match samples {
                1 | 2 => p[0],
                _ => ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8,
            });
        }
        Ok(Self { width, height, px })
    }

    /// Box-filtered to `width` x `height`.
    pub fn resize(&self, width: usize, height: usize) -> Self {
        let mut px = Vec::with_capacity(width * height);
        for y in 0..height {
            let y0 = y * self.height / height;
            let y1 = ((y + 1) * self.height / height).max(y0 + 1).min(self.height);
            for x in 0..width {
                let x0 = x * self.width / width;
                let x1 = ((x + 1) * self.width / width).max(x0 + 1).min(self.width);
                let mut sum = 0u32;
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        sum += self.at(xx, yy) as u32;
                    }
                }
                px.push((sum / ((y1 - y0) * (x1 - x0)) as u32) as u8);
            }
        }
        Self { width, height, px }
    }
}

/// The page picture's place in the phone's screenshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    /// Phone pixels from the screenshot's top to the page picture's top.
    pub offset: f64,
    /// Mean difference of the best match, 0-255.
    pub error: f64,
}

/// Mean absolute difference of page rows `band` placed `dy` rows down the
/// phone picture, or None when too little of the band overlaps.
fn difference(phone: &Gray, page: &Gray, band: (usize, usize), dy: i64) -> Option<f64> {
    let (mut sum, mut n) = (0u64, 0u64);
    for r in band.0..band.1 {
        let y = r as i64 + dy;
        if y < 0 || y >= phone.height as i64 {
            continue;
        }
        let (prow, grow) = (y as usize * phone.width, r * page.width);
        for x in 0..phone.width.min(page.width) {
            sum += (phone.px[prow + x] as i64 - page.px[grow + x] as i64).unsigned_abs();
            n += 1;
        }
    }
    let rows = (band.1 - band.0) as u64 * phone.width.min(page.width) as u64;
    (n * 10 >= rows * 8 && n > 0).then(|| sum as f64 / n as f64)
}

/// Both pictures at `width` columns and rows of `step` phone pixels (fine
/// vertically, where the offset is looked for; coarse across, for speed).
fn scaled(phone: &Gray, page: &Gray, width: usize, step: f64) -> (Gray, Gray) {
    let ph = ((phone.height as f64 / step).round() as usize).max(1);
    // Page pixels to phone pixels: the web view spans the screen's width.
    let k = phone.width as f64 / page.width as f64;
    let gh = ((page.height as f64 * k / step).round() as usize).max(1);
    (phone.resize(width, ph), page.resize(width, gh))
}

fn contrast(page: &Gray, band: (usize, usize)) -> f64 {
    let rows = &page.px[band.0 * page.width..band.1 * page.width];
    let mean = rows.iter().map(|&v| v as f64).sum::<f64>() / rows.len().max(1) as f64;
    (rows.iter().map(|&v| (v as f64 - mean).powi(2)).sum::<f64>() / rows.len().max(1) as f64).sqrt()
}

/// Find the page picture in the phone screenshot.
pub fn fit(phone: &Gray, page: &Gray) -> Result<Fit> {
    if phone.width < 64 || page.width < 64 || page.height < 64 {
        bail!("the pictures are too small to compare");
    }
    // Rows of about a point (a 3x phone: 3 pixels).
    let step = (phone.width as f64 / 400.0).max(1.0);
    let (p, g) = scaled(phone, page, 96, step);
    let band = (g.height / 4, (g.height * 3 / 4).max(g.height / 4 + 1));
    if contrast(&g, band) < 4.0 {
        bail!("the page shows too little to find it on the screen (blank?)");
    }
    let mut scores: Vec<(i64, f64)> =
        (-(band.0 as i64)..p.height as i64).filter_map(|dy| difference(&p, &g, band, dy).map(|d| (dy, d))).collect();
    scores.sort_by(|a, b| a.1.total_cmp(&b.1));
    let &(best, error) = scores.first().context("the page picture does not fit the screen")?;
    // Elsewhere (beyond a few points) nothing may fit nearly as well.
    let runner_up = scores.iter().find(|(dy, _)| (dy - best).abs() > 8).map(|s| s.1).unwrap_or(f64::MAX);
    if error > 24.0 {
        bail!("the page is not what the screen shows (mean difference {error:.0}); is Safari in front?");
    }
    if runner_up - error < 1.5 {
        bail!("the page repeats itself too much to place it on the screen");
    }
    Ok(Fit { offset: best as f64 * step, error })
}

/// `fit` from two PNGs.
pub fn fit_png(phone: &[u8], page: &[u8]) -> Result<Fit> {
    fit(&Gray::decode(phone).context("phone screenshot")?, &Gray::decode(page).context("page picture")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page with detail: stripes and blocks of varying gray.
    fn page(width: usize, height: usize) -> Gray {
        let mut px = Vec::with_capacity(width * height);
        let mut seed = 7u32;
        let mut row_shade = vec![0u8; height];
        for (y, shade) in row_shade.iter_mut().enumerate() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *shade = if (y / 6) % 3 == 0 { (seed >> 16) as u8 } else { 255 };
        }
        for shade in &row_shade {
            for x in 0..width {
                px.push(if x % 40 < 30 { *shade } else { 250 });
            }
        }
        Gray { width, height, px }
    }

    /// The phone: `page` blown up `k` times, placed `offset` rows down on
    /// dark bars.
    fn phone(page: &Gray, k: usize, offset: usize, height: usize) -> Gray {
        let width = page.width * k;
        let mut px = vec![20u8; width * height];
        for y in 0..height {
            if y < offset || (y - offset) / k >= page.height {
                continue;
            }
            for x in 0..width {
                px[y * width + x] = page.at(x / k, (y - offset) / k);
            }
        }
        // A bar over the page's bottom, as Safari's tab bar.
        for y in height - 150..height {
            for x in 0..width {
                px[y * width + x] = 40;
            }
        }
        Gray { width, height, px }
    }

    #[test]
    fn the_page_is_found_where_it_is_on_the_screen() {
        let g = page(393, 700);
        for offset in [0, 162, 300] {
            let p = phone(&g, 3, offset, 2556);
            let fit = fit(&p, &g).unwrap();
            assert!((fit.offset - offset as f64).abs() <= 4.0, "{offset}: {fit:?}");
        }
    }

    #[test]
    fn a_blank_page_is_not_guessed() {
        let g = Gray { width: 393, height: 700, px: vec![255; 393 * 700] };
        let p = phone(&g, 3, 100, 2556);
        assert!(fit(&p, &g).unwrap_err().to_string().contains("too little"));
    }

    #[test]
    fn a_different_screen_is_refused() {
        let g = page(393, 700);
        let other = Gray { width: 1179, height: 2556, px: (0..1179u64 * 2556).map(|i| ((i * 7919) % 251) as u8).collect() };
        assert!(fit(&other, &g).is_err());
    }

    #[test]
    fn png_pictures_decode_to_gray() {
        let mut bytes = Vec::new();
        let mut e = png::Encoder::new(&mut bytes, 2, 1);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(&[255, 255, 255, 255, 0, 0, 0, 255]).unwrap();
        let g = Gray::decode(&bytes).unwrap();
        assert_eq!((g.width, g.height, g.px.clone()), (2, 1, vec![255, 0]));
        assert_eq!(g.resize(1, 1).px, vec![127]);
    }
}
