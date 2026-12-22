//! Panel app state. Device work is polled; disk writes and PNG decoding stay off the window thread.
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use device::{DeviceHandle, apps::{AppInfo, Pending}};

pub const LIMIT: usize = 8;
pub const PAGE: usize = 12;
const DEFAULTS: &[(&str, &str)] = &[
    ("com.apple.mobilesafari", "Safari"),
    ("com.apple.Preferences", "Settings"),
    ("com.apple.mobileslideshow", "Photos"),
    ("com.apple.camera", "Camera"),
];
const SYSTEM: &[&str] = &[
    "com.apple.mobilemail", "com.apple.MobileSMS", "com.apple.mobilephone",
    "com.apple.Maps", "com.apple.Music", "com.apple.mobilenotes",
    "com.apple.mobilecal", "com.apple.reminders", "com.apple.AppStore",
    "com.apple.mobiletimer", "com.apple.calculator", "com.apple.Passbook",
    "com.apple.weather", "com.apple.podcasts", "com.apple.DocumentsApp",
    "com.apple.facetime", "com.apple.findmy", "com.apple.Health",
];

fn defaults() -> Vec<String> { DEFAULTS.iter().map(|(id, _)| (*id).into()).collect() }

pub fn load(path: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else { return defaults() };
    let Ok(ids) = serde_json::from_slice::<Vec<String>>(&bytes) else { return defaults() };
    let mut seen = HashSet::new();
    ids.into_iter().filter(|id| valid_id(id) && seen.insert(id.clone())).take(LIMIT).collect()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 255 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

fn save(path: &Path, ids: &[String]) -> Result<()> {
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(ids)?)?;
    // MoveFileEx replaces an existing destination on Windows.
    #[cfg(windows)]
    use windows::{Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH}, core::HSTRING};
    #[cfg(windows)]
    unsafe { MoveFileExW(&HSTRING::from(tmp.as_os_str()), &HSTRING::from(path.as_os_str()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)?; }
    #[cfg(target_os = "linux")]
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn catalog(apps: &[AppInfo], favorites: &[String]) -> Vec<AppInfo> {
    let mut apps: Vec<_> = apps.iter().filter(|a| !a.is_system || SYSTEM.contains(&a.bundle_id.as_str())
        || DEFAULTS.iter().any(|(id, _)| *id == a.bundle_id) || favorites.contains(&a.bundle_id)).cloned().collect();
    apps.sort_by_cached_key(|a| (a.name.to_lowercase(), a.bundle_id.clone()));
    let mut seen = HashSet::new();
    apps.retain(|a| seen.insert(a.bundle_id.clone()));
    apps
}

pub fn filtered(apps: &[AppInfo], query: &str) -> Vec<AppInfo> {
    let q = query.trim().to_lowercase();
    apps.iter().filter(|a| a.name.to_lowercase().contains(&q) || a.bundle_id.to_lowercase().contains(&q)).cloned().collect()
}

#[derive(Debug, PartialEq, Eq)]
pub struct Icon { pub width: u32, pub height: u32, pub bgra: Vec<u8> }

fn decode(bytes: Vec<u8>) -> Result<Arc<Icon>> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    if reader.info().width > 512 || reader.info().height > 512 { bail!("app icon too large"); }
    let mut pixels = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut pixels)?;
    let channels = match info.color_type {
        png::ColorType::Rgba => 4, png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2, png::ColorType::Grayscale => 1,
        _ => bail!("unsupported icon"),
    };
    let mut bgra = Vec::with_capacity(info.width as usize * info.height as usize * 4);
    for p in pixels[..info.buffer_size()].chunks_exact(channels) {
        let (r, g, b, a) = match channels { 4 => (p[0], p[1], p[2], p[3]), 3 => (p[0], p[1], p[2], 255),
            2 => (p[0], p[0], p[0], p[1]), _ => (p[0], p[0], p[0], 255) };
        let mul = |v: u8| (v as u16 * a as u16 / 255) as u8;
        bgra.extend_from_slice(&[mul(b), mul(g), mul(r), a]);
    }
    Ok(Arc::new(Icon { width: info.width, height: info.height, bgra }))
}

enum Work { Save(Vec<String>), Decode(u64, String, Vec<u8>), Stop }
enum Done { Saved(bool), Icon(u64, String, Result<Arc<Icon>>) }

#[derive(Debug, Clone, PartialEq)]
pub struct Tile { pub id: String, pub name: String, pub starred: bool, pub icon: Option<Arc<Icon>> }
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    pub tiles: Vec<Tile>, pub rows: Vec<Tile>, pub editing: bool, pub query: String,
    pub note: String, pub total: usize, pub offset: usize, pub count: usize, pub launching: bool,
}

pub struct Apps {
    ids: Vec<String>, apps: Option<Vec<AppInfo>>, session: Option<(String, u64)>, generation: u64,
    list: Option<Pending<Arc<Vec<AppInfo>>>>, retry: Instant, list_error: bool,
    icons: HashMap<String, Arc<Icon>>, attempted: HashSet<String>, icon: Option<(String, Pending<Vec<u8>>)>,
    launch: Option<(String, Pending<()>)>,
    pub editing: bool, pub query: String, pub offset: usize,
    tx: mpsc::Sender<Work>, rx: mpsc::Receiver<Done>, work_pending: usize,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Apps {
    pub fn new() -> Self { Self::at(device::paths::data_dir().join("favorites.json")) }
    fn at(path: PathBuf) -> Self {
        let ids = load(&path);
        let (tx, work) = mpsc::channel();
        let (done, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            while let Ok(w) = work.recv() {
                let result = match w {
                    Work::Save(ids) => Done::Saved(save(&path, &ids).is_ok()),
                    Work::Decode(g, id, png) => Done::Icon(g, id, decode(png)),
                    Work::Stop => break,
                };
                if done.send(result).is_err() { break; }
            }
        });
        Self { ids, apps: None, session: None, generation: 0, list: None, retry: Instant::now(), list_error: false,
            icons: HashMap::new(), attempted: HashSet::new(), icon: None, launch: None,
            editing: false, query: String::new(), offset: 0, tx, rx, work_pending: 0, worker: Some(worker) }
    }

    pub fn pending(&self) -> bool { self.launch.is_some() || self.list.is_some() || self.icon.is_some() || self.work_pending > 0 }

    pub fn update(&mut self, device: &DeviceHandle, session: Option<(String, u64)>, visible: bool) -> Option<String> {
        let mut toast = None;
        if self.session != session {
            self.session = session;
            self.generation += 1;
            if let Some((name, _)) = self.launch.take() { toast = Some(format!("Couldn't open {name}")); }
            self.apps = None; self.list = None; self.icon = None;
            self.icons.clear(); self.attempted.clear(); self.offset = 0;
            self.retry = Instant::now(); self.list_error = false;
        }
        while let Ok(done) = self.rx.try_recv() {
            self.work_pending = self.work_pending.saturating_sub(1);
            match done {
                Done::Saved(false) => toast = Some("Couldn't save favorites".into()),
                Done::Icon(g, id, Ok(icon)) if g == self.generation => { self.icons.insert(id, icon); }
                _ => {}
            }
        }
        if let Some((name, pending)) = &mut self.launch {
            match pending.try_recv() {
                Ok(None) => {},
                result => {
                    if result.is_err() { toast = Some(format!("Couldn't open {name}")); }
                    tracing::info!(success = result.is_ok(), "panel app launch finished");
                    self.launch = None;
                }
            }
        }
        if let Some(pending) = &mut self.list {
            match pending.try_recv() {
                Ok(None) => {},
                result => {
                    self.apps = result.ok().flatten().map(|a| catalog(&a, &self.ids));
                    self.list_error = self.apps.is_none(); self.list = None;
                    self.retry = Instant::now() + Duration::from_secs(5);
                    tracing::info!(success = self.apps.is_some(), "panel app list finished");
                }
            }
        }
        if let Some((id, pending)) = &mut self.icon {
            match pending.try_recv() {
                Ok(None) => {},
                result => {
                    if let Ok(Some(png)) = result
                        && self.tx.send(Work::Decode(self.generation, id.clone(), png)).is_ok() { self.work_pending += 1; }
                    self.icon = None;
                }
            }
        }
        if self.session.is_none() || !visible { return toast; }
        if self.apps.is_none() && self.list.is_none() && Instant::now() >= self.retry {
            self.list = device.request_apps(true, false).ok();
            self.list_error = self.list.is_none(); self.retry = Instant::now() + Duration::from_secs(5);
        }
        if self.icon.is_none() && self.apps.is_some() {
            let view = self.view();
            let tiles = if self.editing { &view.rows } else { &view.tiles };
            if let Some(tile) = tiles.iter().find(|t| !self.attempted.contains(&t.id))
                && let Ok(pending) = device.request_app_icon(tile.id.clone()) {
                self.attempted.insert(tile.id.clone()); self.icon = Some((tile.id.clone(), pending));
            }
        }
        toast
    }

    pub fn view(&self) -> View {
        let apps = self.apps.as_deref().unwrap_or(&[]);
        let tile = |a: &AppInfo| Tile { id: a.bundle_id.clone(), name: a.name.clone(), starred: self.ids.contains(&a.bundle_id), icon: self.icons.get(&a.bundle_id).cloned() };
        let tiles = if self.apps.is_some() {
            self.ids.iter().filter_map(|id| apps.iter().find(|a| a.bundle_id == *id)).map(tile).collect()
        } else {
            self.ids.iter().map(|id| Tile { id: id.clone(), name: DEFAULTS.iter().find(|(d, _)| *d == id)
                .map(|(_, name)| (*name).to_string()).unwrap_or_else(|| id.clone()), starred: true, icon: None }).collect()
        };
        let mut choices = apps.to_vec();
        if self.apps.is_some() {
            for id in &self.ids {
                if !apps.iter().any(|a| a.bundle_id == *id) {
                    let name = DEFAULTS.iter().find(|(d, _)| *d == id).map(|(_, n)| *n).unwrap_or(id);
                    choices.push(AppInfo { bundle_id: id.clone(), name: format!("{name} (not installed)"), is_system: false });
                }
            }
            choices.sort_by_cached_key(|a| (a.name.to_lowercase(), a.bundle_id.clone()));
        }
        let matches = filtered(&choices, &self.query);
        let offset = self.offset.min(matches.len().saturating_sub(PAGE));
        let rows = matches.iter().skip(offset).take(PAGE).map(tile).collect();
        let note = if self.session.is_none() { "Connect your iPhone" }
            else if self.list_error { "Couldn't load apps. Retrying..." }
            else if self.apps.is_none() { "Loading apps..." }
            else if self.editing && matches.is_empty() { "No matching apps" }
            else if self.ids.is_empty() { "Choose apps with Edit" } else { "" };
        View { tiles, rows, editing: self.editing, query: self.query.clone(), note: note.into(), total: matches.len(), offset,
            count: self.ids.len(), launching: self.launch.is_some() }
    }

    pub fn edit(&mut self) { self.editing = !self.editing; self.query.clear(); self.offset = 0; }
    pub fn character(&mut self, c: char) {
        if c == '\u{8}' { self.query.pop(); }
        else if !c.is_control() && self.query.len() < 128 { self.query.push(c); }
        self.offset = 0;
    }
    pub fn scroll(&mut self, lines: i32) {
        let max = self.view().total.saturating_sub(PAGE);
        self.offset = self.offset.saturating_add_signed(lines as isize).min(max);
    }
    pub fn toggle(&mut self, index: usize) -> Option<String> {
        let row = self.view().rows.get(index)?.clone();
        if let Some(i) = self.ids.iter().position(|id| *id == row.id) { self.ids.remove(i); }
        else if self.ids.len() < LIMIT { self.ids.push(row.id); }
        else { return Some("Choose up to 8 favorites".into()); }
        tracing::info!(count = self.ids.len(), "panel favorites changed");
        if self.tx.send(Work::Save(self.ids.clone())).is_ok() { self.work_pending += 1; None }
        else { Some("Couldn't save favorites".into()) }
    }
    pub fn launch(&mut self, device: &DeviceHandle, index: usize) -> Option<String> {
        if self.launch.is_some() { return None; }
        let tile = self.view().tiles.get(index)?.clone();
        match device.launch_app(tile.id) {
            Ok(pending) => { self.launch = Some((tile.name, pending)); None }
            Err(_) => Some(format!("Couldn't open {}", tile.name)),
        }
    }
}

impl Drop for Apps {
    fn drop(&mut self) {
        // Finish ordered saves only at shutdown, never during drawing or input.
        let _ = self.tx.send(Work::Stop);
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str, system: bool) -> AppInfo {
        AppInfo { bundle_id: id.into(), name: name.into(), is_system: system }
    }
    fn path() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        std::env::temp_dir().join(format!("lumipane-favorites-{}-{}.json", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
    }

    #[test]
    fn missing_corrupt_and_wrong_shape_use_defaults() {
        let p = path();
        assert_eq!(load(&p), defaults());
        for bytes in ["{broken", "{}", "[123]", "null", "[\"truncated"] {
            std::fs::write(&p, bytes).unwrap();
            assert_eq!(load(&p), defaults());
        }
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn save_replaces_preserves_order_and_empty_is_intentional() {
        let p = path();
        let ids = vec!["org.example.second".into(), "org.example.first".into()];
        save(&p, &defaults()).unwrap();
        save(&p, &ids).unwrap();
        assert_eq!(load(&p), ids);
        save(&p, &[]).unwrap();
        assert!(load(&p).is_empty());
        assert!(!p.with_extension("json.tmp").exists());
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn load_deduplicates_validates_and_limits() {
        let p = path();
        let ids: Vec<_> = ["", "../bad", "bad space", "org.first", "org.first"].into_iter().map(str::to_string)
            .chain((0..12).map(|i| format!("org.app{i}"))).collect();
        std::fs::write(&p, serde_json::to_vec(&ids).unwrap()).unwrap();
        let actual = load(&p);
        assert_eq!(actual.len(), LIMIT);
        assert_eq!(actual[0], "org.first");
        assert_eq!(actual[1], "org.app0");
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn catalog_keeps_common_system_apps_and_filters_case_insensitively() {
        let apps = catalog(&[
            app("org.z", "Zoom", false), app("com.apple.camera", "Camera", true),
            app("com.apple.hidden", "Hidden", true), app("org.a", "Alpha", false),
            app("org.a", "Alpha", false), app("com.apple.pinned", "Pinned", true),
        ], &["com.apple.pinned".into()]);
        assert_eq!(apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Alpha", "Camera", "Pinned", "Zoom"]);
        assert_eq!(filtered(&apps, "  CAM ")[0].name, "Camera");
        assert_eq!(filtered(&apps, "ORG.Z")[0].name, "Zoom");
        assert!(filtered(&apps, "missing").is_empty());
        assert_eq!(filtered(&apps, "").len(), 4);
    }

    #[test]
    fn missing_favorites_hidden_without_losing_saved_ids_and_scroll_is_bounded() {
        let mut state = Apps::at(path());
        state.apps = Some((0..30).map(|i| app(&format!("org.app{i}"), &format!("App {i}"), false)).collect());
        assert!(state.view().tiles.is_empty());
        assert_eq!(state.ids, defaults());
        state.edit();
        state.query = "not installed".into();
        assert_eq!(state.view().rows.len(), defaults().len());
        state.query.clear();
        state.ids.clear();
        state.scroll(999);
        assert_eq!(state.view().offset, 30 - PAGE);
        assert_eq!(state.view().rows.len(), PAGE);
        state.scroll(-999);
        assert_eq!(state.offset, 0);
        state.character('2');
        assert!(state.view().rows.iter().all(|a| a.name.contains('2')));
        state.character('\u{8}');
        assert!(state.query.is_empty());
        state.ids = (0..LIMIT).map(|i| format!("org.app{i}")).collect();
        state.offset = LIMIT;
        assert_eq!(state.toggle(0).as_deref(), Some("Choose up to 8 favorites"));
        assert_eq!(state.ids.len(), LIMIT);
    }

    #[test]
    fn icon_decode_premultiplies_and_rejects_invalid_png() {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&[200, 100, 50, 128]).unwrap();
        }
        let icon = decode(png).unwrap();
        assert_eq!((icon.width, icon.height), (1, 1));
        assert_eq!(icon.bgra, [25, 50, 100, 128]);
        assert!(decode(vec![0, 1, 2]).is_err());
    }

    #[test]
    fn worker_saves_rapid_star_changes_in_order() {
        let p = path();
        let mut state = Apps::at(p.clone());
        state.ids.clear();
        state.apps = Some(vec![app("org.a", "Alpha", false), app("org.b", "Beta", false)]);
        state.edit();
        assert_eq!(state.toggle(0), None);
        assert_eq!(state.toggle(1), None);
        assert_eq!(state.toggle(0), None);
        for _ in 0..3 {
            assert!(matches!(state.rx.recv_timeout(Duration::from_secs(5)).unwrap(), Done::Saved(true)));
        }
        assert_eq!(load(&p), vec!["org.b"]);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn orderly_shutdown_flushes_the_last_selection() {
        let p = path();
        {
            let mut state = Apps::at(p.clone());
            state.ids.clear();
            state.apps = Some(vec![app("org.a", "Alpha", false)]);
            state.edit();
            assert_eq!(state.toggle(0), None);
        }
        assert_eq!(load(&p), vec!["org.a"]);
        std::fs::remove_file(p).unwrap();
    }
}
