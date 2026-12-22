//! Updates: once a day Lumipane asks GitHub for its latest release, and when
//! that one is newer it asks before doing anything. An installed Lumipane
//! downloads the setup, checks it against the SHA-256 GitHub gives for it,
//! runs it and quits (the setup opens the new version, see
//! packaging/Lumipane.iss); a portable copy opens the download page.
//!
//! The network and the question run on threads of their own: the picture and
//! input never wait for them.

mod dialog;

use std::{
    io::Read,
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use winit::{event_loop::ActiveEventLoop, event_loop::EventLoopProxy};

use crate::{App, UserEvent};

const REPO: &str = "opit80/lumipane-iphone-mirroring";
/// The setup's `AppId` (packaging/Lumipane.iss), as its uninstall key.
const UNINSTALL: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{8C8A6AFF-A122-4273-831E-369202308742}_is1";
const DAY: u64 = 24 * 60 * 60;
/// The first look, once the window has settled; then how often it is
/// considered whether a day has passed.
const FIRST: Duration = Duration::from_secs(10);
const AGAIN: Duration = Duration::from_secs(60 * 60);
/// Far more than a setup ever is.
const MAX_SETUP: u64 = 500_000_000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    /// `1.2.3` or `v1.2.3`, nothing else (no pre-releases).
    fn parse(s: &str) -> Option<Self> {
        let mut parts = s.strip_prefix('v').unwrap_or(s).split('.').map(|p| {
            (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).then(|| p.parse().ok()).flatten()
        });
        let v = Self(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(v)
    }

    fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Self(0, 0, 0))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    size: u64,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    version: Version,
    /// `None` when it has no setup that can be checked.
    setup: Option<Setup>,
}

impl Release {
    fn page(&self) -> String {
        format!("https://github.com/{REPO}/releases/tag/v{}", self.version)
    }

    fn setup_name(&self) -> String {
        format!("Lumipane-Setup-{}.exe", self.version)
    }

    /// Built here, never taken from the answer.
    fn setup_url(&self) -> String {
        format!("https://github.com/{REPO}/releases/download/v{}/{}", self.version, self.setup_name())
    }
}

/// GitHub's answer for the latest release.
fn release(json: &str) -> Result<Release> {
    let v: Value = serde_json::from_str(json).context("GitHub's answer")?;
    let tag = v["tag_name"].as_str().context("no tag_name in GitHub's answer")?;
    let version = Version::parse(tag).with_context(|| format!("unexpected release tag {tag:?}"))?;
    let mut release = Release { version, setup: None };
    let name = release.setup_name();
    release.setup = v["assets"].as_array().into_iter().flatten().find(|a| a["name"] == *name).and_then(|a| {
        let size = a["size"].as_u64().filter(|n| (1..=MAX_SETUP).contains(n))?;
        let sha256 = a["digest"].as_str()?.strip_prefix("sha256:")?.to_ascii_lowercase();
        (sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit())).then_some(Setup { size, sha256 })
    });
    Ok(release)
}

/// What is remembered (`updates.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Prefs {
    auto: bool,
    /// When GitHub last answered (Unix seconds).
    checked: u64,
    skip: Option<Version>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { auto: true, checked: 0, skip: None }
    }
}

impl Prefs {
    fn path() -> PathBuf {
        device::paths::data_dir().join("updates.json")
    }

    fn load() -> Self {
        std::fs::read_to_string(Self::path()).map(|s| Self::parse(&s)).unwrap_or_default()
    }

    fn parse(s: &str) -> Self {
        let v: Value = serde_json::from_str(s).unwrap_or_default();
        Self {
            auto: v["auto"].as_bool().unwrap_or(true),
            checked: v["checked"].as_u64().unwrap_or(0),
            skip: v["skip"].as_str().and_then(Version::parse),
        }
    }

    fn json(&self) -> String {
        serde_json::json!({ "auto": self.auto, "checked": self.checked, "skip": self.skip.map(|v| v.to_string()) }).to_string()
    }

    /// Change what is on disk now (the checking thread writes there too).
    fn change(f: impl FnOnce(&mut Self)) -> std::io::Result<()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = LOCK.lock().unwrap();
        let mut p = Self::load();
        f(&mut p);
        std::fs::create_dir_all(device::paths::data_dir())?;
        std::fs::write(Self::path(), p.json())
    }

    /// A day since the last answer (or the clock was set back).
    fn due(&self, now: u64) -> bool {
        self.auto && (now < self.checked || now - self.checked >= DAY)
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Whether Lumipane looks for updates by itself.
pub fn automatic() -> bool {
    Prefs::load().auto
}

#[derive(Debug)]
pub enum Event {
    /// A newer release, and whether the user asked for the check.
    Found(Release, bool),
    /// Checked by hand: nothing newer.
    Current,
    /// Checked by hand, or updating: what went wrong, in plain words.
    Failed(&'static str),
    /// The question was answered, and nothing more happens.
    Done,
    /// The setup is running and waits for this Lumipane to close.
    Installing,
}

/// The window's side of it.
#[derive(Default)]
pub struct Updates {
    /// Found, and waiting for a good moment to ask.
    found: Option<Release>,
    /// The question or the download is on the screen.
    asking: bool,
}

/// Look for updates in the background for as long as Lumipane runs.
pub fn watch(proxy: EventLoopProxy<UserEvent>) {
    if cfg!(debug_assertions) || std::env::var("MIRROR_UPDATE").is_ok_and(|v| v == "0") {
        return;
    }
    let run = move || {
        std::thread::sleep(FIRST);
        loop {
            // A setup that has done its work (one still running stays).
            let _ = std::fs::remove_dir_all(folder());
            let prefs = Prefs::load();
            if prefs.due(unix_now()) {
                match latest() {
                    Ok(r) if r.version > Version::current() && prefs.skip != Some(r.version) => {
                        tracing::info!("Lumipane {} is available", r.version);
                        let _ = proxy.send_event(UserEvent::Update(Event::Found(r, false)));
                    }
                    Ok(r) => tracing::info!("no update to offer (latest release: {})", r.version),
                    Err(e) => tracing::info!("couldn't check for updates: {e:#}"),
                }
            }
            std::thread::sleep(AGAIN);
        }
    };
    if let Err(e) = std::thread::Builder::new().name("updates".into()).spawn(run) {
        tracing::warn!("no update checks: {e}");
    }
}

/// curl.exe comes with Windows; `-q` first: no curlrc has a say here.
fn curl() -> Command {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut c = Command::new(Path::new(&root).join(r"System32\curl.exe"));
    c.args(["-q", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "20", "-A", "Lumipane"])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    c
}

/// Ask GitHub for the latest release. The request says "Lumipane" and
/// nothing about this PC, its phone or its version.
fn latest() -> Result<Release> {
    let out = curl()
        .args(["--max-time", "30", "--max-filesize", "4000000", "-H", "Accept: application/vnd.github+json"])
        .arg(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .output()
        .context("running curl.exe")?;
    ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
    let r = release(&String::from_utf8_lossy(&out.stdout))?;
    if let Err(e) = Prefs::change(|p| p.checked = unix_now()) {
        tracing::warn!("couldn't note the update check: {e}");
    }
    Ok(r)
}

/// How this copy was installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Install {
    User,
    Everyone,
    /// Unzipped, or built from source: replacing it is up to its owner.
    Portable,
}

fn same_folder(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
        _ => false,
    }
}

fn install_kind() -> Install {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let Some(here) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) else {
        return Install::Portable;
    };
    [(HKEY_CURRENT_USER, Install::User), (HKEY_LOCAL_MACHINE, Install::Everyone)]
        .into_iter()
        .find(|(root, _)| install_location(*root).is_some_and(|p| same_folder(&p, &here)))
        .map_or(Install::Portable, |(_, kind)| kind)
}

fn install_location(root: windows::Win32::System::Registry::HKEY) -> Option<PathBuf> {
    use windows::{
        Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW},
        core::{HSTRING, w},
    };
    let mut buf = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    let read = unsafe {
        RegGetValueW(root, &HSTRING::from(UNINSTALL), w!("InstallLocation"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut bytes))
    };
    read.ok().ok()?;
    let len = buf.iter().position(|c| *c == 0)?;
    (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

/// Where the setup is downloaded; emptied by the next check.
fn folder() -> PathBuf {
    device::paths::data_dir().join("update")
}

/// A download, as the progress window sees it.
#[derive(Default)]
struct Progress {
    done: AtomicU64,
    cancel: AtomicBool,
    finished: AtomicBool,
    /// The window saw `finished` and closed by itself; anything else that
    /// closes it is Cancel, even at the last moment.
    seen: AtomicBool,
}

/// Download the setup and check it. The returned handle keeps anything from
/// changing the file until it has been started.
fn download(r: &Release, setup: &Setup, p: &Progress) -> Result<(PathBuf, std::fs::File)> {
    let dir = folder();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(r.setup_name());
    let _ = std::fs::remove_file(&path);
    let mut child = curl()
        .args(["--speed-limit", "1000", "--speed-time", "60", "--max-filesize", &setup.size.to_string(), "-o"])
        .arg(&path)
        .arg(r.setup_url())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("running curl.exe")?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if p.cancel.load(Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&path);
            bail!("cancelled");
        }
        p.done.store(std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0), Relaxed);
        std::thread::sleep(Duration::from_millis(100));
    };
    ensure!(status.success(), "the download failed ({status})");
    p.done.store(setup.size, Relaxed);
    let checked = checked(&path, setup);
    if checked.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    Ok((path, checked?))
}

/// Open the file so that no one can write to it, and compare it with what
/// GitHub said it is.
fn checked(path: &Path, setup: &Setup) -> Result<std::fs::File> {
    const FILE_SHARE_READ: u32 = 1;
    let mut f = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)?;
    let mut bytes = Vec::with_capacity(setup.size as usize);
    f.read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == setup.size, "the setup is {} bytes, not {}", bytes.len(), setup.size);
    ensure!(device::ddi::sha256_hex(&bytes) == setup.sha256, "the setup doesn't match GitHub's SHA-256; not running it");
    Ok(f)
}

/// The setup's options: a progress window but no questions, into the same
/// place, and Lumipane opened again at the end.
fn setup_args(kind: Install, log: &Path) -> Vec<String> {
    let scope = if kind == Install::Everyone { "/ALLUSERS" } else { "/CURRENTUSER" };
    vec!["/SILENT".into(), "/NORESTART".into(), scope.into(), "/RELAUNCH=1".into(), format!("/LOG={}", log.display())]
}

/// Ask about the release, and do what the user says. Runs on its own thread.
fn ask(r: &Release, hwnd: isize) -> Event {
    let kind = install_kind();
    let setup = r.setup.as_ref().filter(|_| kind != Install::Portable);
    match dialog::ask(hwnd, &r.version.to_string(), &Version::current().to_string(), &r.page(), setup.is_some()) {
        dialog::Choice::Later => return Event::Done,
        dialog::Choice::Skip => {
            if let Err(e) = Prefs::change(|p| p.skip = Some(r.version)) {
                tracing::warn!("couldn't note the skipped version: {e}");
            }
            return Event::Done;
        }
        dialog::Choice::Update => {}
    }
    let Some(setup) = setup else {
        dialog::open(&r.page());
        return Event::Done;
    };
    let progress = Arc::new(Progress::default());
    let got = std::thread::scope(|s| {
        let work = s.spawn(|| {
            let got = download(r, setup, &progress);
            progress.finished.store(true, Relaxed);
            got
        });
        dialog::progress(hwnd, &r.version.to_string(), setup.size, &progress);
        if !progress.seen.load(Relaxed) {
            progress.cancel.store(true, Relaxed);
        }
        work.join().unwrap_or_else(|_| bail!("the download thread failed"))
    });
    let (path, _open) = match got {
        _ if progress.cancel.load(Relaxed) => return Event::Done,
        Ok(got) => got,
        Err(e) => {
            tracing::warn!("update: {e:#}");
            return Event::Failed("Couldn't download the update");
        }
    };
    let log = device::paths::data_dir().join("logs").join("update.log");
    tracing::info!("starting the setup for Lumipane {}", r.version);
    match Command::new(&path).args(setup_args(kind, &log)).spawn() {
        Ok(_) => Event::Installing,
        Err(e) => {
            tracing::warn!("couldn't start the setup: {e}");
            Event::Failed("Couldn't start the update")
        }
    }
}

impl App {
    /// "Check for updates now" in the settings menu.
    pub fn check_for_updates(&mut self) {
        if self.updates.asking {
            return;
        }
        self.toast("Checking for updates…", 30.0);
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let ev = match latest() {
                Ok(r) if r.version > Version::current() => Event::Found(r, true),
                Ok(_) => Event::Current,
                Err(e) => {
                    tracing::warn!("couldn't check for updates: {e:#}");
                    Event::Failed("Couldn't check for updates")
                }
            };
            let _ = proxy.send_event(UserEvent::Update(ev));
        });
    }

    pub fn set_automatic_updates(&mut self, on: bool) {
        match Prefs::change(|p| p.auto = on) {
            Ok(()) => self.toast(if on { "Lumipane checks for updates once a day" } else { "Lumipane won't check for updates by itself" }, 3.0),
            Err(e) => {
                tracing::warn!("couldn't save the update choice: {e}");
                self.toast("Couldn't save that choice", 3.0);
            }
        }
    }

    pub fn update_event(&mut self, el: &ActiveEventLoop, ev: Event) {
        match ev {
            Event::Found(r, by_hand) => {
                if self.updates.asking {
                    return;
                }
                self.updates.found = Some(r);
                if by_hand {
                    self.toast_until = Some(std::time::Instant::now());
                    self.ask_update();
                }
            }
            Event::Current => self.toast(format!("Lumipane {} is the latest version", Version::current()), 4.0),
            Event::Failed(what) => {
                self.updates.asking = false;
                self.toast(what, 5.0);
            }
            Event::Done => self.updates.asking = false,
            Event::Installing => self.quit(el),
        }
    }

    /// Ask about an update found in the background, once it doesn't
    /// interrupt anything.
    pub fn offer_update(&mut self) {
        if self.updates.found.is_none() || self.updates.asking {
            return;
        }
        let busy = self.recording.is_some()
            || self.display.is_some()
            || self.display_setup
            || self.opening.is_some()
            || self.screenshot_busy
            || self.gesture.active()
            || !self.keys_down.is_empty()
            || crate::onboarding::first_run();
        let here = self.window.as_ref().is_some_and(|w| w.has_focus() && w.fullscreen().is_none());
        if here && !busy {
            self.ask_update();
        }
    }

    fn ask_update(&mut self) {
        let Some(r) = self.updates.found.take() else { return };
        self.updates.asking = true;
        // Keys held for the phone would stay down behind the question.
        self.release_all();
        let (proxy, hwnd) = (self.proxy.clone(), self.hwnd);
        std::thread::spawn(move || {
            let _ = proxy.send_event(UserEvent::Update(ask(&r, hwnd)));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0a87f7a2cacb6e5d29f4fc47bff9f5a54665ba9d56dbc3cce2bc57d843443479";

    fn answer(tag: &str, name: &str, digest: &str, size: u64) -> String {
        serde_json::json!({ "tag_name": tag, "assets": [
            { "name": "SHA256SUMS.txt", "size": 187, "digest": format!("sha256:{HASH}") },
            { "name": name, "size": size, "digest": digest, "browser_download_url": "https://elsewhere.example/x.exe" },
        ] })
        .to_string()
    }

    #[test]
    fn versions_compare_as_numbers() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("v1.10.0") > v("1.9.9"));
        assert!(v("2.0.0") > v("1.99.99"));
        assert_eq!(v("v1.0.0"), v("1.0.0"));
        for bad in ["", "1.0", "1.0.0.0", "1.0.0-beta", "vv1.0.0", "1..0", "+1.0.0", "1.0.99999999999"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert!(Version::current() > Version(0, 0, 0));
    }

    #[test]
    fn reads_the_release_and_builds_its_address() {
        let r = release(&answer("v1.2.0", "Lumipane-Setup-1.2.0.exe", &format!("sha256:{HASH}"), 33_834_203)).unwrap();
        assert_eq!(r.setup, Some(Setup { size: 33_834_203, sha256: HASH.into() }));
        assert_eq!(
            r.setup_url(),
            "https://github.com/opit80/lumipane-iphone-mirroring/releases/download/v1.2.0/Lumipane-Setup-1.2.0.exe"
        );
    }

    #[test]
    fn a_setup_that_cannot_be_checked_is_not_offered() {
        let setup = |name: &str, digest: &str, size| release(&answer("v1.2.0", name, digest, size)).unwrap().setup;
        let good = format!("sha256:{HASH}");
        assert_eq!(setup("Lumipane-Setup-1.1.0.exe", &good, 10), None, "another version's");
        assert_eq!(setup("Lumipane-Setup-1.2.0.exe", "", 10), None);
        assert_eq!(setup("Lumipane-Setup-1.2.0.exe", "sha256:1234", 10), None);
        assert_eq!(setup("Lumipane-Setup-1.2.0.exe", &good, 0), None);
        assert_eq!(setup("Lumipane-Setup-1.2.0.exe", &good, MAX_SETUP + 1), None);
        assert!(release("{}").is_err());
        assert!(release("not json").is_err());
        assert!(release(&answer("../../x", "a", &good, 1)).is_err());
    }

    #[test]
    fn checks_once_a_day_unless_turned_off() {
        let p = Prefs { checked: 1_000_000, ..Prefs::default() };
        assert!(Prefs::default().due(1_000_000));
        assert!(!p.due(1_000_000 + DAY - 1));
        assert!(p.due(1_000_000 + DAY));
        assert!(p.due(999_999), "the clock was set back");
        assert!(!Prefs { auto: false, ..p }.due(u64::MAX));
    }

    #[test]
    fn remembers_choices_and_survives_a_broken_file() {
        let p = Prefs { auto: false, checked: 7, skip: Version::parse("1.2.3") };
        assert_eq!(Prefs::parse(&p.json()), p);
        assert_eq!(Prefs::parse("{"), Prefs::default());
    }

    #[test]
    fn only_the_exact_setup_passes() {
        let path = std::env::temp_dir().join(format!("lumipane-update-test-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let held = checked(&path, &Setup { size: 3, sha256: abc.into() }).unwrap();
        assert!(std::fs::write(&path, b"abd").is_err(), "it can't be changed while it is held");
        drop(held);
        assert!(checked(&path, &Setup { size: 4, sha256: abc.into() }).is_err());
        std::fs::write(&path, b"abd").unwrap();
        assert!(checked(&path, &Setup { size: 3, sha256: abc.into() }).is_err());
        std::fs::remove_file(&path).unwrap();
    }

    /// The setup script and this file must agree.
    #[test]
    fn matches_the_setup_script() {
        let iss = include_str!("../../../packaging/Lumipane.iss");
        let id = UNINSTALL.rsplit_once('\\').unwrap().1.strip_suffix("_is1").unwrap();
        assert!(iss.contains(&format!("AppId={{{id}")));
        assert!(iss.contains("OutputBaseFilename=Lumipane-Setup-{#AppVersion}"));
        assert!(iss.contains("{param:RELAUNCH|0}"));
        assert!(iss.contains(r"Local\Lumipane.SingleInstance"));
        assert!(setup_args(Install::User, Path::new("x")).contains(&"/RELAUNCH=1".to_string()));
        assert!(setup_args(Install::Everyone, Path::new("x")).contains(&"/ALLUSERS".to_string()));
    }
}
