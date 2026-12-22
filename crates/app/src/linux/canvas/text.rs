//! Shared catalog for CPU painters; only shaping and rasterization take its lock.
//!
//! Keep the complete fallback catalog and cosmic-text's generic defaults so
//! arbitrary phone/app/file names, emoji and metrics remain unchanged. Prepared
//! layouts retain immutable glyph images; all clipping/blending happens later.
use cosmic_text::{CacheKey, FontSystem, PhysicalGlyph, SwashCache, SwashContent, SwashImage};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, OnceLock},
};

pub(crate) struct TextSystem {
    pub fonts: FontSystem,
    pub cache: SwashCache,
    images: HashMap<CacheKey, Option<Arc<SwashImage>>>,
    image_bytes: usize,
}
impl TextSystem {
    pub fn new() -> Self {
        Self::from_fonts(FontSystem::new())
    }
    fn from_fonts(fonts: FontSystem) -> Self {
        Self {
            fonts,
            cache: SwashCache::new(),
            images: HashMap::new(),
            image_bytes: 0,
        }
    }
    /// One catalog snapshot at UI startup, before entering the present loop.
    /// No font scan or shared mutex on subsequent stats cache misses, including
    /// new digits, fractional origins, resize, scale changes and fallback text.
    pub fn independent() -> Self {
        let (locale, db) =
            with_text(|system| (system.fonts.locale().to_owned(), system.fonts.db().clone()));
        Self::from_fonts(FontSystem::new_with_locale_and_db(locale, db))
    }
    pub fn bound_cache(&mut self) {
        if self.images.len() > 4096
            || self.image_bytes > 8 * 1024 * 1024
            || self.cache.image_cache.len() > 4096
            || self.cache.outline_command_cache.len() > 4096
        {
            self.images.clear();
            self.image_bytes = 0;
            self.cache = SwashCache::new();
        }
    }
    fn image(&mut self, key: CacheKey) -> Option<Arc<SwashImage>> {
        self.bound_cache();
        self.images
            .entry(key)
            .or_insert_with(|| {
                // Transfer the raster to an Arc rather than copying glyph bytes
                // per painter. Swash keeps only its reusable scaler context.
                self.cache.get_image(&mut self.fonts, key);
                let image = self.cache.image_cache.remove(&key).flatten();
                image.map(|image| {
                    self.image_bytes += image.data.len();
                    Arc::new(image)
                })
            })
            .clone()
    }
}

pub(crate) fn with_text<T>(prepare: impl FnOnce(&mut TextSystem) -> T) -> T {
    static TEXT: OnceLock<Mutex<TextSystem>> = OnceLock::new();
    let mut system = TEXT
        .get_or_init(|| Mutex::new(TextSystem::new()))
        .lock()
        .unwrap();
    #[cfg(test)]
    let start = std::time::Instant::now();
    system.bound_cache();
    let result = prepare(&mut system);
    #[cfg(test)]
    let held = start.elapsed();
    drop(system);
    #[cfg(test)]
    timing::record(held);
    result
}

#[derive(Default)]
pub(crate) struct PreparedText {
    glyphs: Vec<(PhysicalGlyph, Arc<SwashImage>)>,
}
impl PreparedText {
    pub fn push(&mut self, system: &mut TextSystem, glyph: PhysicalGlyph) {
        if let Some(image) = system.image(glyph.cache_key) {
            self.glyphs.push((glyph, image));
        }
    }
    fn bytes(&self) -> usize {
        // Conservatively count shared images once per glyph. This also bounds
        // retained layouts after the raster cache has evicted its own Arcs.
        self.glyphs.len() * std::mem::size_of::<(PhysicalGlyph, Arc<SwashImage>)>()
            + self
                .glyphs
                .iter()
                .map(|(_, image)| image.data.len())
                .sum::<usize>()
    }
    pub fn draw(
        &self,
        pixmap: &mut tiny_skia::Pixmap,
        clip: [i32; 4],
        offset: (i32, i32),
        color: [u8; 4],
    ) {
        for (glyph, image) in &self.glyphs {
            let left = offset.0 + glyph.x + image.placement.left;
            let top = offset.1 + glyph.y - image.placement.top;
            let width = image.placement.width as i32;
            let height = image.placement.height as i32;
            for y in clip[1].max(top)..clip[3].min(top + height) {
                for x in clip[0].max(left)..clip[2].min(left + width) {
                    let i = ((y - top) * width + x - left) as usize;
                    // Match SwashCache::with_pixels exactly: mask coverage
                    // replaces base alpha; colour glyphs ignore the base RGBA.
                    let rgba = match image.content {
                        SwashContent::Mask => [color[0], color[1], color[2], image.data[i]],
                        SwashContent::Color => image.data[i * 4..i * 4 + 4].try_into().unwrap(),
                        SwashContent::SubpixelMask => continue, // also unpainted by cosmic-text
                    };
                    let alpha = rgba[3] as u32;
                    let offset = (y as usize * pixmap.width() as usize + x as usize) * 4;
                    // Preserve glyph order and per-glyph integer rounding.
                    // Flattening overlapping glyphs onto a transparent line
                    // image first would change the result over a background.
                    for (dst, src) in pixmap.data_mut()[offset..offset + 4]
                        .iter_mut()
                        .zip([rgba[0], rgba[1], rgba[2], 255])
                    {
                        *dst =
                            ((src as u32 * alpha + *dst as u32 * (255 - alpha) + 127) / 255) as u8;
                    }
                }
            }
        }
    }
}

/// Per-painter layout cache: a hit needs neither FontSystem nor its mutex.
/// Full physical geometry participates in the caller's key, including subpixels.
pub(crate) struct LayoutCache<K> {
    entries: VecDeque<(K, Arc<PreparedText>)>,
    bytes: usize,
}
impl<K> Default for LayoutCache<K> {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            bytes: 0,
        }
    }
}
impl<K: PartialEq> LayoutCache<K> {
    pub fn get(&mut self, key: &K) -> Option<Arc<PreparedText>> {
        let index = self.entries.iter().position(|(stored, _)| stored == key)?;
        let entry = self.entries.remove(index).unwrap();
        let result = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(result)
    }
    pub fn insert(&mut self, key: K, text: PreparedText, key_bytes: usize) -> Arc<PreparedText> {
        const LIMIT: usize = 4 * 1024 * 1024;
        let bytes = text.bytes() + key_bytes;
        let text = Arc::new(text);
        // Do not retain oversized arbitrary editor/file text.
        if bytes > LIMIT || key_bytes > 16 * 1024 {
            return text;
        }
        // Clear by byte budget, evict oldest by count. The budget deliberately
        // overcounts keys removed by count, avoiding an unbounded key ledger.
        if self.bytes + bytes > LIMIT {
            self.entries.clear();
            self.bytes = 0;
        }
        if self.entries.len() == 64 {
            self.entries.pop_front();
        }
        self.bytes += bytes;
        self.entries.push_back((key, Arc::clone(&text)));
        text
    }
}

#[cfg(test)]
pub(crate) mod timing {
    use std::{cell::RefCell, time::Duration};
    thread_local! {
        static HELD: RefCell<Option<Vec<Duration>>> = const { RefCell::new(None) };
    }
    pub fn record(duration: Duration) {
        HELD.with_borrow_mut(|held| {
            if let Some(held) = held {
                held.push(duration);
            }
        });
    }
    pub fn capture<T>(operation: impl FnOnce() -> T) -> (T, Vec<Duration>) {
        HELD.with_borrow_mut(|held| *held = Some(Vec::new()));
        let result = operation();
        let held = HELD.with_borrow_mut(|held| held.take().unwrap());
        (result, held)
    }
}
