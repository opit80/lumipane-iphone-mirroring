//! Session-scoped device APIs. Window callers queue through `DeviceHandle`,
//! then poll `Pending::try_recv` on window events or await `Pending::receive`
//! on a worker. No Tokio runtime is needed by the caller; no UI callback runs
//! on the network thread. Dropping a pending result cancels queued or active work.

use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use idevice::{
    IdeviceError, ReadWrite, RsdService,
    core_device::AppServiceClient,
    installation_proxy::InstallationProxyClient,
    springboardservices::SpringBoardServicesClient,
};
use tokio::{sync::{Semaphore, mpsc, oneshot}, task::JoinSet, time::Instant};

use crate::{screenshot::{self, Screenshot}, services::Services};

const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(5);
const APP_TIMEOUT: Duration = Duration::from_secs(10);
static DEBUG_STARTED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    pub bundle_id: String,
    pub name: String,
    pub is_system: bool,
}

/// One response. Poll on the window thread; `Ok(None)` means pending.
/// A disconnected/replaced session returns an error and never replays work.
/// `receive().await` is for async workers; do not block the window on it.
pub struct Pending<T>(oneshot::Receiver<Result<T>>);

impl<T> Pending<T> {
    pub(crate) fn new(rx: oneshot::Receiver<Result<T>>) -> Self {
        Self(rx)
    }

    pub fn try_recv(&mut self) -> Result<Option<T>> {
        match self.0.try_recv() {
            Ok(result) => result.map(Some),
            Err(oneshot::error::TryRecvError::Empty) => Ok(None),
            Err(oneshot::error::TryRecvError::Closed) => bail!("device API session ended"),
        }
    }

    pub async fn receive(self) -> Result<T> {
        self.0.await.context("device API session ended")?
    }
}

#[derive(Clone, Default)]
pub(crate) struct Source(Arc<Mutex<Option<Active>>>);

struct Active {
    tx: mpsc::Sender<Envelope>,
    slots: Arc<Semaphore>,
}

struct Envelope {
    command: Command,
    _slot: tokio::sync::OwnedSemaphorePermit,
}

impl Source {
    fn queue<T>(&self, build: impl FnOnce(Work<T>) -> Command) -> Result<Pending<T>> {
        let state = self.0.lock().unwrap();
        let active = state.as_ref().context("no active phone session")?;
        let slot = active.slots.clone().try_acquire_owned().context("device API busy")?;
        let (reply, rx) = oneshot::channel();
        active.tx.try_send(Envelope { command: build(Work { reply, requested: Instant::now() }), _slot: slot })
            .map_err(|_| anyhow!("device API busy or session ended"))?;
        Ok(Pending(rx))
    }

    pub(crate) fn screenshot(&self) -> Result<Pending<Screenshot>> {
        self.queue(Command::Screenshot)
    }

    pub(crate) fn apps(&self, include_system: bool, refresh: bool) -> Result<Pending<Arc<Vec<AppInfo>>>> {
        self.queue(|reply| Command::List { include_system, refresh, reply })
    }

    pub(crate) fn icon(&self, bundle_id: String) -> Result<Pending<Vec<u8>>> {
        validate_bundle_id(&bundle_id)?;
        self.queue(|reply| Command::Icon { bundle_id, reply })
    }

    pub(crate) fn launch(&self, bundle_id: String) -> Result<Pending<()>> {
        validate_bundle_id(&bundle_id)?;
        self.queue(|reply| Command::Launch { bundle_id, reply })
    }
}

struct Work<T> {
    reply: oneshot::Sender<Result<T>>,
    requested: Instant,
}

impl<T> Work<T> {
    async fn run(mut self, operation: &'static str, limit: Duration, future: impl Future<Output = Result<T>>) {
        if self.reply.is_closed() { return; }
        tracing::info!(operation, queued_ms = self.requested.elapsed().as_millis() as u64, "device API request");
        let deadline = self.requested + limit;
        let result = if Instant::now() >= deadline {
            Err(anyhow!("device API {operation} timed out in queue"))
        } else {
            tokio::select! {
                biased;
                _ = self.reply.closed() => {
                    tracing::info!(operation, "device API request cancelled");
                    return;
                }
                result = tokio::time::timeout_at(deadline, future) => {
                    result.unwrap_or_else(|_| Err(anyhow!("device API {operation} timed out")))
                }
            }
        };
        let elapsed_ms = self.requested.elapsed().as_millis() as u64;
        match &result {
            Ok(_) => tracing::info!(operation, elapsed_ms, "device API completed"),
            Err(error) => tracing::warn!(operation, elapsed_ms, "device API failed: {error:#}"),
        }
        let _ = self.reply.send(result);
    }
}

enum Command {
    Screenshot(Work<Screenshot>),
    List { include_system: bool, refresh: bool, reply: Work<Arc<Vec<AppInfo>>> },
    Icon { bundle_id: String, reply: Work<Vec<u8>> },
    Launch { bundle_id: String, reply: Work<()> },
}

impl Command {
    async fn run(self, worker: Arc<tokio::sync::Mutex<Worker>>) {
        match self {
            Self::Screenshot(reply) => reply.run("screenshot", SCREENSHOT_TIMEOUT, async {
                worker.lock().await.capture().await
            }).await,
            Self::List { include_system, refresh, reply } => reply.run("app list", APP_TIMEOUT, async {
                worker.lock().await.list(include_system, refresh).await
            }).await,
            Self::Icon { bundle_id, reply } => reply.run("app icon", SCREENSHOT_TIMEOUT, async {
                worker.lock().await.icon(&bundle_id).await
            }).await,
            Self::Launch { bundle_id, reply } => reply.run("launch app", APP_TIMEOUT, async {
                let worker = worker.lock().await;
                let mut lease = worker.services.acquire().await?;
                let tunnel = lease.tunnel();
                launch(tunnel, &bundle_id).await?;
                lease.keep();
                Ok(())
            }).await,
        }
    }
}

/// Owns the API worker and its cache for exactly one streaming session.
pub(crate) struct Session {
    source: Source,
    task: tokio::task::JoinHandle<()>,
    stop: Option<oneshot::Sender<()>>,
}

impl Session {
    pub(crate) fn start(source: &Source, services: Services) -> Self {
        let (tx, rx) = mpsc::channel(8);
        let (stop, stopped) = oneshot::channel();
        let worker = Worker { services, cache: Cache::default() };
        let task = tokio::spawn(worker.run(rx, stopped));
        *source.0.lock().unwrap() = Some(Active { tx, slots: Arc::new(Semaphore::new(8)) });
        Self { source: source.clone(), task, stop: Some(stop) }
    }

    pub(crate) async fn stop(&mut self) {
        self.source.0.lock().unwrap().take();
        if let Some(stop) = self.stop.take() { let _ = stop.send(()); }
        let _ = (&mut self.task).await;
        tracing::info!("device API session stopped; pending requests cancelled");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.source.0.lock().unwrap().take();
        self.task.abort();
    }
}

#[derive(Default)]
struct Cache {
    users: Option<Arc<Vec<AppInfo>>>,
    all: Option<Arc<Vec<AppInfo>>>,
}

impl Cache {
    fn get(&self, include_system: bool) -> Option<Arc<Vec<AppInfo>>> {
        if include_system { self.all.clone() } else { self.users.clone() }
    }

    fn store(&mut self, entries: Vec<AppInfo>, include_system: bool) -> Arc<Vec<AppInfo>> {
        let entries = Arc::new(entries);
        if include_system {
            self.users = Some(Arc::new(entries.iter().filter(|a| !a.is_system).cloned().collect()));
            self.all = Some(entries.clone());
        } else {
            self.users = Some(entries.clone());
        }
        entries
    }
}

struct Worker {
    services: Services,
    cache: Cache,
}

impl Worker {
    async fn run(self, mut rx: mpsc::Receiver<Envelope>, mut stopped: oneshot::Receiver<()>) {
        let worker = Arc::new(tokio::sync::Mutex::new(self));
        // Timers run independently of the serialized service/cache access.
        let mut tasks = JoinSet::new();
        let mut debug = std::env::var("MIRROR_DEBUG_DEVICE_API").as_deref() == Ok("1")
            && !DEBUG_STARTED.swap(true, Ordering::Relaxed);
        let debug_at = Instant::now() + Duration::from_secs(3);
        loop {
            tokio::select! {
                biased;
                _ = &mut stopped => break,
                command = rx.recv() => {
                    let Some(envelope) = command else { break };
                    let worker = worker.clone();
                    tasks.spawn(async move {
                        let _slot = envelope._slot;
                        envelope.command.run(worker).await;
                    });
                }
                _ = tokio::time::sleep_until(debug_at), if debug => {
                    debug = false;
                    let worker = worker.clone();
                    tasks.spawn(async move { worker.lock().await.debug_probe().await; });
                }
                result = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(Err(error)) = result {
                        tracing::warn!("device API task failed: {error}");
                    }
                }
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }

    async fn capture(&self) -> Result<Screenshot> {
        let mut lease = self.services.acquire().await?;
        let tunnel = lease.tunnel();
        let shot = screenshot::capture(tunnel).await?;
        lease.keep();
        Ok(shot)
    }

    async fn list(&mut self, include_system: bool, refresh: bool) -> Result<Arc<Vec<AppInfo>>> {
        if refresh { self.cache = Cache::default(); }
        if let Some(entries) = self.cache.get(include_system) {
            tracing::info!(include_system, count = entries.len(), "device API app list cache hit");
            return Ok(entries);
        }
        let mut lease = None;
        let mut client: InstallationProxyClient = if self.services.usb().is_some() {
            self.services.connect_lockdown().await?
        } else {
            let connection = lease.insert(self.services.acquire().await?);
            connection.tunnel().connect_rsd().await.context("installation proxy RSD service")?
        };
        let mut entries = parse_apps(client.get_apps(Some("User"), None).await.context("list user apps")?, false);
        if include_system {
            entries.extend(parse_apps(client.get_apps(Some("System"), None).await.context("list system apps")?, true));
        }
        sort_apps(&mut entries);
        if let Some(lease) = lease { lease.keep(); }
        tracing::info!(include_system, count = entries.len(), "device API app list fetched");
        Ok(self.cache.store(entries, include_system))
    }

    async fn icon(&mut self, bundle_id: &str) -> Result<Vec<u8>> {
        let mut lease = None;
        let mut client: SpringBoardServicesClient = if self.services.usb().is_some() {
            self.services.connect_lockdown().await?
        } else {
            let connection = lease.insert(self.services.acquire().await?);
            connection.tunnel().connect_rsd().await.context("SpringBoard RSD icon service")?
        };
        let bytes = client.get_icon_pngdata(bundle_id.to_owned()).await.context("fetch app icon")?;
        let png = screenshot::validate(bytes).await?.png;
        if let Some(lease) = lease { lease.keep(); }
        Ok(png)
    }

    async fn debug_probe(&mut self) {
        tracing::info!("device API debug probe started");
        let started = Instant::now();
        let result = async {
            let shot = tokio::time::timeout(SCREENSHOT_TIMEOUT, self.capture())
                .await.context("debug screenshot timed out")??;
            let path = crate::paths::data_dir().join("logs").join("phone-screenshot.png");
            tokio::fs::create_dir_all(path.parent().unwrap()).await?;
            tokio::fs::write(&path, &shot.png).await?;
            tracing::info!(width = shot.width, height = shot.height, bytes = shot.png.len(),
                elapsed_ms = started.elapsed().as_millis() as u64, "device API debug screenshot saved: {}", path.display());
            Ok::<_, anyhow::Error>(())
        }.await;
        if let Err(error) = result { tracing::warn!("device API debug screenshot failed: {error:#}"); }
        let started = Instant::now();
        match tokio::time::timeout(APP_TIMEOUT, self.list(true, true)).await {
            Ok(Ok(entries)) => {
                let first: Vec<_> = entries.iter().take(10).map(|a| a.bundle_id.as_str()).collect();
                tracing::info!(count = entries.len(), ?first, elapsed_ms = started.elapsed().as_millis() as u64,
                    "device API debug app list");
            }
            Ok(Err(error)) => tracing::warn!("device API debug app list failed: {error:#}"),
            Err(_) => tracing::warn!("device API debug app list timed out"),
        }
    }
}

fn validate_bundle_id(bundle_id: &str) -> Result<()> {
    if bundle_id.is_empty() || bundle_id.len() > 255
        || !bundle_id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')) {
        bail!("invalid app bundle identifier");
    }
    Ok(())
}

fn parse_apps(entries: HashMap<String, plist::Value>, is_system: bool) -> Vec<AppInfo> {
    entries.into_iter().filter_map(|(key, value)| {
        let dict = value.as_dictionary()?;
        let text = |key| dict.get(key).and_then(plist::Value::as_string).map(str::trim).filter(|s| !s.is_empty());
        let bundle_id = text("CFBundleIdentifier").filter(|s| validate_bundle_id(s).is_ok())
            .or_else(|| validate_bundle_id(&key).ok().map(|_| key.as_str()))?;
        let name = text("CFBundleDisplayName").or_else(|| text("CFBundleName")).unwrap_or(bundle_id);
        Some(AppInfo { bundle_id: bundle_id.to_owned(), name: name.to_owned(), is_system })
    }).collect()
}

fn sort_apps(entries: &mut Vec<AppInfo>) {
    entries.sort_by(|a, b| a.bundle_id.cmp(&b.bundle_id));
    entries.dedup_by(|a, b| a.bundle_id == b.bundle_id);
    entries.sort_by_cached_key(|a| (a.name.to_lowercase(), a.bundle_id.clone()));
}

// This concrete wrapper avoids generic lifetime errors in spawned RSD tasks.
struct Apps(AppServiceClient<Box<dyn ReadWrite>>);

impl RsdService for Apps {
    fn rsd_service_name() -> std::borrow::Cow<'static, str> { "com.apple.coredevice.appservice".into() }
    async fn from_stream(stream: Box<dyn ReadWrite>) -> Result<Self, IdeviceError> {
        Ok(Self(AppServiceClient::new(stream).await?))
    }
}

/// Shared launch path for queued UI requests and Safari clipboard navigation.
pub(crate) async fn launch(connection: &mut crate::services::Connection, bundle_id: &str) -> Result<()> {
    validate_bundle_id(bundle_id)?;
    let started = Instant::now();
    tracing::info!(bundle_id, "device API launch requested");
    let result = tokio::time::timeout(APP_TIMEOUT, async {
        let mut client = connection.connect_rsd::<Apps>().await.context("app RSD service")?;
        client.0.launch_application(bundle_id, &[], false, false, None, None, None).await.context("launch app")?;
        Ok(())
    }).await.context("app launch timed out").and_then(|r| r);
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(()) => tracing::info!(bundle_id, elapsed_ms, "device API launch completed"),
        Err(error) => tracing::warn!(bundle_id, elapsed_ms, "device API launch failed: {error:#}"),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(values: &[(&str, plist::Value)]) -> plist::Value {
        plist::Value::Dictionary(values.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
    }

    #[test]
    fn names_and_identifiers_use_valid_fallbacks() {
        let entries = HashMap::from([
            ("map.key".into(), entry(&[("CFBundleIdentifier", "app.actual".into()),
                ("CFBundleDisplayName", " Display ".into()), ("CFBundleName", "Internal".into())])),
            ("app.internal".into(), entry(&[("CFBundleDisplayName", 4.into()), ("CFBundleName", "Internal".into())])),
            ("app.fallback".into(), entry(&[("CFBundleDisplayName", "  ".into())])),
            ("app.badid".into(), entry(&[("CFBundleIdentifier", "invalid id".into())])),
            ("bad key".into(), entry(&[])),
            ("app.badvalue".into(), plist::Value::Boolean(true)),
        ]);
        let mut apps = parse_apps(entries, true);
        sort_apps(&mut apps);
        assert_eq!(apps.len(), 4);
        let name = |id: &str| apps.iter().find(|a| a.bundle_id == id).unwrap().name.as_str();
        assert_eq!(name("app.actual"), "Display");
        assert_eq!(name("app.internal"), "Internal");
        assert_eq!(name("app.fallback"), "app.fallback");
        assert_eq!(name("app.badid"), "app.badid");
        assert!(apps.iter().all(|a| a.is_system));
    }

    #[test]
    fn ordering_is_stable_and_bundle_ids_are_unique() {
        let app = |id: &str, name: &str| AppInfo { bundle_id: id.into(), name: name.into(), is_system: false };
        let mut apps = vec![app("app.z", "Zulu"), app("app.b", "alpha"), app("app.a", "Alpha"), app("app.a", "Alpha")];
        sort_apps(&mut apps);
        assert_eq!(apps.iter().map(|a| a.bundle_id.as_str()).collect::<Vec<_>>(), ["app.a", "app.b", "app.z"]);
    }

    #[test]
    fn cache_keeps_system_choices_separate_and_reuses_arc() {
        let mut cache = Cache::default();
        cache.store(vec![AppInfo { bundle_id: "user.app".into(), name: "User".into(), is_system: false }], false);
        assert!(cache.get(true).is_none());
        let all = cache.store(vec![
            AppInfo { bundle_id: "user.app".into(), name: "User".into(), is_system: false },
            AppInfo { bundle_id: "system.app".into(), name: "System".into(), is_system: true },
        ], true);
        assert!(Arc::ptr_eq(&all, &cache.get(true).unwrap()));
        assert_eq!(cache.get(false).unwrap().len(), 1);
    }

    #[test]
    fn bundle_validation_rejects_empty_and_control_characters() {
        for id in ["", "app id", "app\nname", "../app"] { assert!(validate_bundle_id(id).is_err()); }
        assert!(validate_bundle_id(&"a".repeat(256)).is_err());
        assert!(validate_bundle_id("com.apple.mobilesafari").is_ok());
    }

    #[test]
    fn queue_is_bounded_and_unavailable_outside_a_session() {
        let source = Source::default();
        assert!(source.screenshot().is_err());
        let (tx, mut rx) = mpsc::channel(1);
        *source.0.lock().unwrap() = Some(Active { tx, slots: Arc::new(Semaphore::new(1)) });
        let mut first = source.screenshot().unwrap();
        assert!(first.try_recv().unwrap().is_none());
        assert!(source.screenshot().is_err());
        let command = rx.try_recv().unwrap();
        source.0.lock().unwrap().take();
        drop(command);
        assert!(first.try_recv().is_err());
        assert!(source.screenshot().is_err());
    }

    #[tokio::test]
    async fn deadlines_include_queue_time_and_results_report_errors() {
        let (reply, rx) = oneshot::channel::<Result<()>>();
        Work { reply, requested: Instant::now() - Duration::from_secs(2) }
            .run("test", Duration::from_secs(1), async { panic!("expired work ran") }).await;
        assert!(Pending(rx).receive().await.unwrap_err().to_string().contains("timed out"));
        let (reply, rx) = oneshot::channel();
        Work { reply, requested: Instant::now() }.run("test", APP_TIMEOUT, async { Ok(42) }).await;
        assert_eq!(Pending(rx).receive().await.unwrap(), 42);
    }

    #[tokio::test]
    async fn dropped_receivers_cancel_queued_side_effects() {
        let (reply, rx) = oneshot::channel::<Result<()>>();
        drop(rx);
        Work { reply, requested: Instant::now() }.run("test", APP_TIMEOUT, async { panic!("cancelled work ran") }).await;
    }

    #[tokio::test]
    async fn deadline_expires_while_service_is_busy() {
        let busy = tokio::sync::Mutex::new(());
        let _guard = busy.lock().await;
        let (reply, rx) = oneshot::channel::<Result<()>>();
        Work { reply, requested: Instant::now() }.run("test", Duration::from_millis(20), async {
            let _guard = busy.lock().await;
            panic!("busy service was entered");
        }).await;
        assert!(Pending(rx).receive().await.unwrap_err().to_string().contains("timed out"));
    }

    #[tokio::test]
    async fn dropping_receiver_cancels_work_waiting_for_service() {
        let busy = Arc::new(tokio::sync::Mutex::new(()));
        let guard = busy.clone().lock_owned().await;
        let (reply, rx) = oneshot::channel::<Result<()>>();
        let task = tokio::spawn(async move {
            Work { reply, requested: Instant::now() }.run("test", APP_TIMEOUT, async {
                let _guard = busy.lock().await;
                panic!("cancelled service was entered");
            }).await;
        });
        tokio::task::yield_now().await;
        drop(rx);
        tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap();
        drop(guard);
    }

    #[tokio::test]
    async fn session_stop_cancels_queued_requests_and_disables_source() {
        let (tunnel, _peer) = crate::conn::tests::fake_media_tunnel();
        let services = Services::new(crate::services::Connector::usb(crate::conn::NoDelayUsbmux::test_device("unused-test-device", 0), &tunnel));
        let source = Source::default();
        let mut session = Session::start(&source, services.clone());
        let pending = source.screenshot().unwrap();
        session.stop().await;
        assert!(pending.receive().await.is_err());
        assert!(source.screenshot().is_err());
        services.close().await;
        assert!(services.acquire().await.is_err());
    }
}
